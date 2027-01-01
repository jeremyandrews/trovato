//! Admin routes for content translation management.
//!
//! Provides a side-by-side translation UI for translating items into
//! different languages. One screen serves every kind that is translated:
//! content, media, tiles and menu links. What differs between them, who opens it
//! and which page of the admin it is under, is in `translation_home`.

use std::collections::HashSet;

use super::flash;
use crate::routes::routing::{Erase as _, get, post};
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::{Form, Router};
use tower_sessions::Session;
use uuid::Uuid;

use crate::content::moderation::Request;
use crate::content::revision_compare::field_labels;
use crate::content::submission::PostedForm;
use crate::content::translation::{self, Part};
use crate::content::translation_drafts::{self, Asked, InWork};
use crate::content::translation_history::{
    OriginalChange, TranslationDeletion, TranslationVersion,
};
use crate::content::{RevisionAccess, RevisionSelection};
use crate::form::{FormElement, ValidationError};
use crate::i18n::UiMessage;
use crate::models::{Item, User};
use crate::state::AppState;

use super::admin_form;
use super::helpers::{
    PageId, render_admin_template, render_error, render_forbidden, render_not_found,
    render_server_error, require_login,
};
use super::item::{self, CompareQuery, History, Offers};
use super::translation_home::{self, Home};
use crate::tap::UserContext;
use crate::tools::ToolError;

/// The form that writes one language's translation of an item.
const TRANSLATION_FORM_ID: &str = "content_translation_form";

/// The form that removes one language's translation of an item.
const TRANSLATION_DELETE_FORM_ID: &str = "content_translation_delete_form";

/// The form that deletes one language's translation of an item for good.
const DELETE_FOR_GOOD_FORM_ID: &str = "translation_delete_for_good_form";

/// The hidden field that names the newest version Delete for good was asked of.
const NEWEST_NAME: &str = "_newest";

/// The hidden field that says how many versions it was asked of.
const VERSIONS_NAME: &str = "_versions";

/// The posted names that are not translated field values: the form
/// machinery (every `_` name) and the submit button.
const SUBMIT_NAME: &str = "op";

/// The name of the action that prefills the form with a machine translation.
///
/// A `_` name, so it can never be a content field's machine name: the save
/// treats every `_` name as form machinery.
const PREFILL_NAME: &str = "_prefill";

/// The hidden field that carries "this started from a machine draft" from the
/// prefilled form to the save.
const MACHINE_DRAFT_NAME: &str = "_machine_draft";

/// The hidden field that names the version of the original the form shows.
const SOURCE_NAME: &str = "_source_revision";

/// The hidden field that names the version of the translation the form shows.
const SEEN_NAME: &str = "_version";

/// What [`SEEN_NAME`] holds when there was no translation to show.
const SEEN_NOTHING: &str = "none";

/// The box of a type without a workflow that says whether readers get the words.
const PUBLISHED_NAME: &str = "_published";

/// The hidden field that says that the form had the box: one that is not ticked
/// is not sent, and a form from before there was one publishes.
const PUBLISHED_BOX_NAME: &str = "_published_box";

/// The select of the states of a moderated type's workflow. A `_` name, as the
/// others, so that it is no field's.
const STATE_NAME: &str = "_moderation_state";

/// What the usage and the form call the action.
const PREFILL_LABEL: &str = "Prefill with machine translation";

/// Create the content translation admin router.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/admin/content/{id}/translate", get(translation_list))
        .route(
            "/admin/content/{id}/translate/{lang}",
            get(translation_edit).post(translation_save.erased()),
        )
        .route(
            "/admin/content/{id}/translate/{lang}/delete",
            post(translation_delete),
        )
        .route(
            "/admin/content/{id}/translate/{lang}/revisions",
            get(translation_revisions),
        )
        .route(
            "/admin/content/{id}/translate/{lang}/revisions/compare",
            get(translation_compare),
        )
        .route(
            "/admin/content/{id}/translate/{lang}/revisions/{rev_id}",
            get(translation_revision),
        )
        .route(
            "/admin/content/{id}/translate/{lang}/revert/{rev_id}",
            post(translation_revert),
        )
        .route(
            "/admin/content/{id}/translate/{lang}/delete-for-good",
            get(delete_for_good_page).post(delete_for_good.erased()),
        )
        .layer(axum::middleware::from_fn(super::admin_confirm::ask_first))
}

/// A stored field value as a form field shows it: a string as it is,
/// nothing as empty, anything else as its JSON.
fn as_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::String(s) => s.clone(),
        serde_json::Value::Null => String::new(),
        // A long text stored with its text format: the form shows the text.
        serde_json::Value::Object(o)
            if o.get("value").is_some_and(serde_json::Value::is_string) =>
        {
            as_text(&o["value"])
        }
        other => other.to_string(),
    }
}

/// The name of the box that holds the title of the link field `field`.
fn link_title_name(field: &str) -> String {
    format!("{field}_title")
}

/// The title of a stored link value, empty when it has none.
fn link_title(value: Option<&serde_json::Value>) -> String {
    crate::content::field_value::form_link_title(value)
}

/// What the translation form has besides the words.
struct Around {
    /// Whether it offers a machine translation.
    offer_prefill: bool,
    /// Whether its words started from one.
    machine_draft: bool,
    /// What asks whether readers get the words: the states of a moderated type's
    /// workflow, or [`published_box`].
    publishing: Vec<(String, FormElement)>,
    /// The version of the translation it was opened with, or [`SEEN_NOTHING`].
    seen: Option<String>,
}

/// The box of a type without a workflow, and the field that says it was there.
fn published_box(ticked: bool) -> Vec<(String, FormElement)> {
    let published = FormElement::checkbox()
        .title("Published")
        .description(
            "Without it the words are saved as a draft, and what is on the site stays there.",
        )
        .default_value(ticked);
    let marker = FormElement::hidden().default_value("1");
    vec![
        (PUBLISHED_NAME.to_string(), published),
        (PUBLISHED_BOX_NAME.to_string(), marker),
    ]
}

/// The translation form for `item` in `lang`, showing `values` (the title and
/// each translatable field by name).
///
/// The fields are the content type's own, so the form is built from the type
/// rather than from a fixed list: its `Text` and `TextLong` fields and the titles
/// of its links, unless the field is the same in every language
/// ([`Part`]). A value of another kind that a language has of its own is kept
/// by a save ([`kept_values`]). A type that has gone away leaves the title,
/// which is always translatable because it is a column.
///
/// A long text field edited in the rich text editor has it here too, in the
/// format of the original, which is the one a translation is stored in. A
/// format `may_use` refuses leaves the plain box.
///
/// `fields` are those of the type that the translator may view.
///
/// Each field's hint is its original text. That is a value the form templates
/// cannot put into their words, so `original` translates the hint here.
fn translation_form(
    item: &Item,
    lang: &str,
    fields: &[&trovato_sdk::types::FieldDefinition],
    values: &std::collections::HashMap<String, String>,
    original: &dyn Fn(UiMessage) -> String,
    may_use: &dyn Fn(&str) -> bool,
    around: Around,
) -> crate::form::Form {
    use crate::content::rich_text;
    use trovato_sdk::types::FieldType;

    let value = |name: &str| values.get(name).cloned().unwrap_or_default();
    let mut form = crate::form::Form::new(TRANSLATION_FORM_ID)
        .action(format!("/admin/content/{}/translate/{lang}", item.id))
        .element(
            "title",
            FormElement::textfield()
                .title("Title")
                .description(original(
                    UiMessage::new("Original: {text}").arg("text", item.title.clone()),
                ))
                .default_value(value("title"))
                .required()
                .weight(0),
        );
    for (weight, field) in (1..).zip(fields) {
        if Part::of(field) == Part::Shared {
            continue;
        }
        let element = match field.field_type {
            FieldType::Text { .. } => FormElement::textfield(),
            FieldType::TextLong => {
                let format = rich_text::format_without_select(item.fields.get(&field.field_name));
                rich_text::attach(FormElement::textarea(6), field, |f| {
                    f == format && may_use(f)
                })
            }
            // A link's address is the same in every language; its title is
            // text to translate, in a box of its own.
            FieldType::Link => {
                let title = link_title(item.fields.get(&field.field_name));
                if title.is_empty() {
                    continue;
                }
                let name = link_title_name(&field.field_name);
                let hint = original(UiMessage::new("Original: {text}").arg("text", title));
                let default = value(&name);
                form = form.element(
                    name,
                    FormElement::textfield()
                        .title(field.label.clone())
                        .description(hint)
                        .default_value(default)
                        .weight(weight),
                );
                continue;
            }
            _ => continue,
        };
        let source = item
            .fields
            .get(&field.field_name)
            .map(as_text)
            .unwrap_or_default();
        let hint = if source.is_empty() {
            original(UiMessage::new("The original is empty."))
        } else {
            original(UiMessage::new("Original: {text}").arg("text", source))
        };
        form = form.element(
            field.field_name.clone(),
            element
                .title(field.label.clone())
                .description(hint)
                .default_value(value(&field.field_name))
                .weight(weight),
        );
    }
    if let Some(shown) = item.current_revision_id {
        form = form.element(
            SOURCE_NAME,
            FormElement::hidden()
                .default_value(value(SOURCE_NAME).parse().unwrap_or(shown).to_string())
                .weight(998),
        );
    }
    if let Some(seen) = around.seen {
        form = form.element(
            SEEN_NAME,
            FormElement::hidden().default_value(seen).weight(998),
        );
    }
    for (name, element) in around.publishing {
        form = form.element(name, element.weight(997));
    }
    // Save is first in the page, so Enter in a text box saves rather than
    // asks a provider.
    form = form
        .element(
            MACHINE_DRAFT_NAME,
            FormElement::hidden()
                .default_value(if around.machine_draft { "1" } else { "0" })
                .weight(999),
        )
        .element(
            SUBMIT_NAME,
            FormElement::submit("Save translation").weight(1000),
        );
    if around.offer_prefill {
        form = form.element(
            PREFILL_NAME,
            FormElement::submit(PREFILL_LABEL)
                .attribute("class", "button--secondary")
                .weight(1001),
        );
    }
    form
}

/// The values `words`, a stored translation, has of fields the form does not ask
/// for, those the translator may not view (`unseen`) among them: a save of the
/// form keeps them.
fn kept_values(
    words: &serde_json::Value,
    fields: &[trovato_sdk::types::FieldDefinition],
    unseen: &HashSet<String>,
) -> serde_json::Map<String, serde_json::Value> {
    use trovato_sdk::types::FieldType;
    let asked = |field: &&trovato_sdk::types::FieldDefinition| {
        matches!(
            field.field_type,
            FieldType::Text { .. } | FieldType::TextLong | FieldType::Link
        ) && !unseen.contains(&field.field_name)
    };
    let mut kept = words.as_object().cloned().unwrap_or_default();
    for field in fields.iter().filter(asked) {
        kept.remove(&field.field_name);
    }
    kept
}

/// The form that removes the `lang` translation of item `id`. It asks first
/// on the confirmation page (routes::admin_confirm), with the question and
/// button its hidden fields carry, already translated; its own button says the
/// same.
fn delete_form_for(id: Uuid, lang: &str, question: String, label: String) -> crate::form::Form {
    crate::form::Form::new(TRANSLATION_DELETE_FORM_ID)
        .action(format!(
            "/admin/content/{id}/translate/{lang}/delete?confirm"
        ))
        .element(
            "_confirm",
            FormElement::hidden().default_value(question).weight(0),
        )
        .element(
            "_confirm_label",
            FormElement::hidden().default_value(label.clone()).weight(1),
        )
        .element(
            SUBMIT_NAME,
            FormElement::submit(label)
                .attribute("class", "button--danger")
                .weight(10),
        )
}

/// List available translations for an item.
///
/// GET /admin/content/{id}/translate
async fn translation_list(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
) -> Response {
    // Who may translate the item is decided on the whole of it; the page gets it
    // without the fields they may not see.
    let (_, user_ctx, _) = match opened(&state, &session, id).await {
        Ok(opened) => opened,
        Err(refusal) => return refusal,
    };
    let Some(item) = seen_item(&state, &user_ctx, id).await else {
        return render_not_found();
    };

    let languages = &state.known_languages();
    let default_lang = &state.default_language();

    // List existing translations via ItemService
    let translations = match state.items().list_translations(id).await {
        Ok(t) => t,
        Err(e) => {
            tracing::error!(error = %e, item_id = %id, "failed to list translations");
            return render_server_error("Failed to load translations");
        }
    };

    // What is not on the site is named only to who may translate the item, by
    // the state it is in.
    let workflow = translation_home::workflow_of(&state, &item).await;
    let standings = state
        .items()
        .translation_standings(id, workflow.as_ref())
        .await;
    let mut standings = match standings {
        Ok(standings) => standings,
        Err(e) => {
            tracing::error!(error = %e, item_id = %id, "failed to list the item's languages");
            return render_server_error("Failed to load translations");
        }
    };
    if !state.items().may_translate(&item, &user_ctx).await {
        standings.clear();
    }
    let standings: std::collections::HashMap<String, serde_json::Value> = standings
        .into_iter()
        .map(|s| {
            let label = match (&workflow, &s.state) {
                (Some(workflow), Some(state)) if !s.published || s.draft => {
                    Some(workflow.label(state))
                }
                (None, _) if s.draft => Some("Draft".to_string()),
                _ => None,
            };
            let standing = serde_json::json!({
                "title": s.title, "published": s.published, "state": label,
            });
            (s.language, standing)
        })
        .collect();

    // What is not known is not said to be a change.
    let (changed, unknown): (Vec<_>, Vec<_>) = match original_changes(&state, id, &user_ctx).await {
        Ok((_, changes)) => changes.into_iter().partition(|(_, change)| change.kept),
        Err(refusal) => return refusal,
    };
    let languages_of = |of: Vec<(String, OriginalChange)>| -> Vec<String> {
        of.into_iter().map(|c| c.0).collect()
    };

    let mut context = tera::Context::new();
    context.insert("changed", &languages_of(changed));
    context.insert("source_gone", &languages_of(unknown));
    context.insert("item", &item);
    context.insert("languages", languages);
    context.insert("standings", &standings);
    context.insert("default_language", default_lang);
    context.insert("translations", &translations);
    // The languages by name (Spanish, not es), as the language admin names them.
    context.insert(
        "language_names",
        &crate::models::Language::names(state.db()).await,
    );
    context.insert("item_id", &id.to_string());
    // `page--admin.html` reads `path` to mark the active admin menu entry.
    let home = Home::of(&state, &user_ctx, &item).await;
    context.insert("path", &home.place(&translation_home::languages_path(id)));
    context.insert("original", &home.original);

    render_admin_template(
        &state,
        &crate::routes::helpers::get_user_context(&session, &state).await,
        "admin/content-translate-list.html",
        context,
    )
    .await
}

/// Edit a translation for a specific language.
///
/// GET /admin/content/{id}/translate/{lang}
async fn translation_edit(
    State(state): State<AppState>,
    session: Session,
    Path((id, lang)): Path<(Uuid, String)>,
) -> Response {
    let (user, _, _) = match opened(&state, &session, id).await {
        Ok(opened) => opened,
        Err(refusal) => return refusal,
    };
    Box::pin(render_translation_edit(
        &state,
        &session,
        &user,
        id,
        &lang,
        None,
        &[],
        None,
    ))
    .await
}

/// The translation screen for item `id` in `lang`: the form, showing the
/// stored translation or, when a submission is shown again with `errors`,
/// the `posted` values; and below it the form that removes the translation.
async fn render_translation_edit(
    state: &AppState,
    session: &Session,
    user: &User,
    id: Uuid,
    lang: &str,
    posted: Option<&PostedForm>,
    errors: &[ValidationError],
    machine_note: Option<String>,
) -> Response {
    // Same bar as the list, and the same field filtering: the side-by-side form
    // puts every field of the original on the page.
    let user_ctx = super::helpers::admin_user_context(state, user).await;
    let Some(item) = seen_item(state, &user_ctx, id).await else {
        return render_not_found();
    };

    // Check language is valid
    if !state.known_languages().iter().any(|l| l == lang) {
        return render_not_found();
    }

    // The words to go on from: those on the site, a draft that waits beside
    // them, or the words of a translation that was removed. Of what is not on
    // the site only who may translate the item is told.
    let may_translate = state.items().may_translate(&item, &user_ctx).await;
    let in_work = match state.items().translation_in_work(id, lang).await {
        Ok(in_work) => in_work,
        Err(e) => {
            tracing::error!(error = %e, item_id = %id, language = %lang, "failed to load translation");
            return render_server_error("Failed to load the translation");
        }
    };
    let in_work = in_work
        .map(|mut work| {
            work.waiting = work.waiting.filter(|_| may_translate);
            work
        })
        .filter(|work| may_translate || work.is_published());
    let published = in_work.as_ref().is_some_and(InWork::is_published);

    // The translatable fields come from the item's content type, so the form
    // renders whatever that type declares rather than a fixed pair of boxes.
    let content_type = state.content_types().get(&item.item_type);
    let definitions = content_type.as_ref().map_or(&[][..], |ct| &ct.fields);
    let unseen = state
        .items()
        .unseen_words(&item, definitions, &user_ctx)
        .await;

    // What the fields show: what was posted, when it is shown again, or else
    // the stored translation.
    let stored = in_work.as_ref().map(InWork::latest);
    let values: std::collections::HashMap<String, String> = match (posted, stored) {
        (Some(posted), _) => posted
            .0
            .iter()
            .filter(|(k, _)| !k.starts_with('_') || k == SOURCE_NAME)
            .cloned()
            .collect(),
        (None, Some(t)) => {
            let words = translation::whole_words(&t.fields, &item.fields, definitions);
            let mut values: std::collections::HashMap<String, String> = words
                .as_object()
                .map(|fields| {
                    fields
                        .iter()
                        .filter(|(k, _)| !unseen.contains(*k))
                        .map(|(k, v)| (k.clone(), as_text(v)))
                        .collect()
                })
                .unwrap_or_default();
            values.insert("title".to_string(), t.title.clone());
            for field in definitions {
                if matches!(field.field_type, trovato_sdk::types::FieldType::Link)
                    && !unseen.contains(&field.field_name)
                {
                    let title = link_title(words.get(&field.field_name));
                    values.insert(link_title_name(&field.field_name), title);
                }
            }
            values
        }
        (None, None) => std::collections::HashMap::new(),
    };

    let path = format!("/admin/content/{id}/translate/{lang}");
    let names = crate::models::Language::names(state.db()).await;
    let name_of = |code: &str| names.get(code).cloned().unwrap_or_else(|| code.to_string());
    let language = name_of(lang);
    // What is known of a translation there is: what changed on the original
    // since, and whether this user may delete it for good.
    let mut original_change = None;
    let mut delete_for_good = None;
    if stored.is_some() {
        let (original, mut changes) = match original_changes(state, id, &user_ctx).await {
            Ok(found) => found,
            Err(refusal) => return refusal,
        };
        if let Some(change) = changes.remove(lang) {
            original_change = Some(change_shown(state, &original, &change, &user_ctx).await);
        }
        let may_delete = state.items().check_access(&original, "delete", &user_ctx);
        if may_delete.await.unwrap_or(false) {
            delete_for_good = Some(format!("{path}/delete-for-good"));
        }
    }
    let text = super::admin_nav::AdminText::for_page(state, &user_ctx, &path).await;
    let locale = state.locale().map(|l| &**l);
    let translated = |message: UiMessage| message.text(locale, &text.lang);
    // The action is offered when the provider the operator chose can be
    // reached, and to someone who may use it: the built in provider is the AI
    // provider, which asks for `use ai`.
    let offer_prefill = (!crate::services::text_translate::uses_ai(state)
        || user_ctx.can("use ai"))
        && crate::services::text_translate::available(state).await;
    // A translation started from a machine draft stays marked as one until it
    // is replaced: the stored flag, or the draft on the screen now.
    let machine_draft = machine_note.is_some()
        || match posted {
            Some(posted) => posted.get(MACHINE_DRAFT_NAME) == Some("1"),
            None => stored.is_some_and(|words| words.ai_generated),
        };
    let permitted_formats = crate::content::submission::permitted_text_formats(&user_ctx);
    let shown: Vec<_> = definitions
        .iter()
        .filter(|field| !unseen.contains(&field.field_name))
        .collect();
    // What a translation has no words for, named on the form that does not ask;
    // not what the kernel writes, which nobody can change.
    let mut same: Vec<String> = shown
        .iter()
        .filter(|field| !crate::content::media::is_system_field(field))
        .filter_map(|field| match Part::of(field) {
            Part::Shared => Some(field.label.clone()),
            Part::Title => Some(translated(
                UiMessage::new("{field} (address)").arg("field", field.label.clone()),
            )),
            Part::Whole => None,
        })
        .collect();
    same.extend(
        translation_home::shared_facts(item.kind)
            .into_iter()
            .map(&translated),
    );
    // Whether readers get the words: by the type's workflow, or by a box.
    let workflow = translation_home::workflow_of(state, &item).await;
    let drafted = stored.is_some_and(|words| words.is_draft(workflow.as_ref()));
    let publishing = match &workflow {
        Some(workflow) => {
            let current = stored.map_or_else(
                || workflow.default_state.clone(),
                |words| translation_drafts::state_of(workflow, words),
            );
            let mut states = super::item_form::moderation_element(
                &user_ctx,
                &text,
                workflow,
                &current,
                STATE_NAME,
                "You may not change the state of this translation.",
            );
            // The choice of a form that is shown again stays.
            if let Some(chosen) = posted.and_then(|p| p.get(STATE_NAME))
                && let Some(select) = states.1.children.get_mut(STATE_NAME)
            {
                select.default_value = Some(serde_json::json!(chosen));
            }
            vec![states]
        }
        None => published_box(match posted {
            Some(posted) => posted.contains(PUBLISHED_NAME),
            None => !drafted,
        }),
    };
    // The version whose words these are, or that there were none. A form shown
    // again says what it was opened with, which can be nothing at all: whatever
    // came meanwhile it did not show.
    let seen = match posted {
        Some(posted) => posted.get(SEEN_NAME).map(str::to_string),
        None => Some(
            stored
                .and_then(|words| words.version)
                .map_or_else(|| SEEN_NOTHING.to_string(), |version| version.to_string()),
        ),
    };
    let form = translation_form(
        &item,
        lang,
        &shown,
        &values,
        &translated,
        &|format| permitted_formats.iter().any(|f| f == format),
        Around {
            offer_prefill,
            machine_draft,
            publishing,
            seen,
        },
    );
    let form_html = match admin_form::render(state, session, user, form, errors).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    // A language is taken off the site by who may archive it, on a moderated type.
    let may_remove = translation_drafts::decide(
        workflow.as_ref(),
        in_work.as_ref(),
        Asked::Save(Request::Status(0), &user_ctx),
        true,
    )
    .is_ok();
    let delete_form_html = if published && may_remove {
        let form = delete_form_for(
            id,
            lang,
            translated(
                UiMessage::new(
                    "Remove the {language} translation from the site? Readers get the original \
                     instead. Its words are kept, and saving them here again brings it back.",
                )
                .arg("language", language.clone()),
            ),
            translated(
                UiMessage::new("Remove the {language} translation")
                    .arg("language", language.clone()),
            ),
        );
        match admin_form::render(state, session, user, form, &[]).await {
            Ok(html) => Some(html),
            Err(response) => return response,
        }
    } else {
        None
    };

    let mut context = tera::Context::new();
    context.insert("item", &item);
    context.insert("language", &language);
    context.insert("original_language", &name_of(&item.language));
    context.insert("original_change", &original_change);
    context.insert("delete_for_good", &delete_for_good);
    context.insert("default_language", &state.default_language());
    context.insert("translated", &published);
    // A draft that waits, and what it is compared with; a draft with nothing on
    // the site; or words that were taken off it.
    let waiting = in_work.as_ref().and_then(|work| {
        let draft = work.waiting.as_ref()?.version?;
        let on_site = work.row.version.filter(|_| published)?;
        Some(format!(
            "{path}/revisions/compare?from={on_site}&to={draft}"
        ))
    });
    context.insert("compare_draft", &waiting);
    let draft = !published && drafted;
    context.insert("draft", &draft);
    context.insert("moderated", &workflow.is_some());
    if stored.is_some() {
        context.insert("local_tasks", &language_tasks(&path, false));
    }
    context.insert("removed", &(stored.is_some() && !published && !draft));
    context.insert("item_id", &id.to_string());
    context.insert("form", &form_html);
    context.insert("machine_note", &machine_note);
    context.insert("machine_draft", &machine_draft);
    context.insert("delete_form", &delete_form_html);
    context.insert("shared", &same.join(", "));
    // `page--admin.html` reads `path` to mark the active admin menu entry.
    let home = Home::of(state, &user_ctx, &item).await;
    context.insert("path", &home.place(&path));
    context.insert("original", &home.original);

    render_admin_template(
        state,
        &user_ctx,
        "admin/content-translate-edit.html",
        context,
    )
    .await
}

/// The item whose translations the session's user opens, with that user, or the
/// response that refuses it: every address of the screen that shows a form or
/// takes one starts here.
///
/// Who may open it is the kind's to say ([`translation_home::may_open`]). An
/// item that cannot be translated, or that this user may not view, gets the
/// answer a missing one does: 404, or 403 for who does not translate content,
/// who is told nothing about any item.
async fn opened(
    state: &AppState,
    session: &Session,
    id: Uuid,
) -> Result<(User, UserContext, Item), Response> {
    let user = require_login(state, session).await?;
    let user_ctx = super::helpers::admin_user_context(state, &user).await;
    let refused = || render_forbidden("You do not have permission to translate this item.");
    let items = state.items();
    let found = items.load_original(id).await.ok().flatten();
    let item = match found {
        Some(item)
            if items
                .check_access(&item, "view", &user_ctx)
                .await
                .unwrap_or(false) =>
        {
            item
        }
        _ if user_ctx.can(crate::content::TRANSLATE_CONTENT) => return Err(render_not_found()),
        _ => return Err(refused()),
    };
    if translation_home::may_open(state, &user_ctx, &item).await {
        Ok((user, user_ctx, item))
    } else {
        Err(refused())
    }
}

/// Item `id` as `user_ctx` may see it, without the fields they may not; `None`
/// when they may not see it, or it is not translated.
async fn seen_item(state: &AppState, user_ctx: &UserContext, id: Uuid) -> Option<Item> {
    let items = state.items();
    let item = items.load_original(id).await.ok().flatten()?;
    let seen = items.filter_loaded(item, user_ctx, "view").await;
    seen.ok().flatten()
}

/// Save a translation for one language.
///
/// POST /admin/content/{id}/translate/{lang}
///
/// The words are written by the tool `item_translation_save`, which ends in the
/// write every other caller makes.
async fn translation_save(
    State(state): State<AppState>,
    session: Session,
    Path((id, lang)): Path<(Uuid, String)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    // The user goes on to the save, which refuses a translated value for a field
    // they may not edit: a translation writes field values like any other save.
    let (user, user_ctx, item) = match opened(&state, &session, id).await {
        Ok(opened) => opened,
        Err(refusal) => return refusal,
    };

    // A language the site does not know is a 404, exactly as it is on the GET:
    // the two have to agree, or the form renders at a URL that refuses to save.
    if !state.known_languages().iter().any(|l| l == &lang) {
        return render_not_found();
    }

    // Translating an item into the language it is already written in would
    // produce a row the overlay then applies on top of the original, which is
    // at best a no-op and at worst a second, diverging copy of the same text.
    if lang == item.language {
        return render_error(
            "This item is already written in that language. Translate it into a different one.",
        );
    }

    if posted.contains(PREFILL_NAME) {
        return Box::pin(prefill(
            &state, &session, &user, &user_ctx, id, &lang, posted,
        ))
        .await;
    }

    // The form token and saved state, checked after the permission and the
    // item so an unauthorized caller learns nothing from the difference.
    let title = posted.get("title").unwrap_or_default().trim().to_string();
    let mut errors = Vec::new();
    if title.chars().count() > translation::TITLE_MAX {
        errors.push(ValidationError::field("title", "The title is too long."));
    }
    if title.is_empty() {
        errors.push(ValidationError::field(
            "title",
            "A translation needs a title.",
        ));
    }
    let content_type = state.content_types().get(&item.item_type);
    let definitions = content_type.as_ref().map_or(&[][..], |ct| &ct.fields);
    errors.extend(translation_home::refuse_shared_values(
        item.kind,
        definitions,
        posted.0.iter().map(|(name, _)| name.as_str()),
    ));
    let form_state = match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        TRANSLATION_FORM_ID,
        errors,
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => {
            return Box::pin(render_translation_edit(
                &state,
                &session,
                &user,
                id,
                &lang,
                Some(&posted),
                &errors,
                None,
            ))
            .await;
        }
        Err(Err(response)) => return response,
    };

    // Same exclusion rule the content form uses: `_`-prefixed keys are form
    // machinery, `title` is carried on its own column, and the submit button
    // is no field. A box left empty is a field not translated: the overlay
    // then leaves the original in place, where an empty string would blank it
    // in this language (a link or a city the translator never touched).
    //
    // A long text whose original carries a text format is saved with that
    // format, through the same parse an edit goes through: the format must be
    // one this editor may use, and the filter of that format runs when the
    // translation is shown, whether the text was typed or came from a
    // machine draft.
    let permitted = crate::content::submission::permitted_text_formats(&user_ctx);
    // What this language has that the form does not ask for stays: of a draft
    // that waits, and of a translation that was removed, too.
    let stored = match state.items().translation_in_work(id, &lang).await {
        Ok(stored) => stored
            .map(|work| work.latest().fields.clone())
            .unwrap_or_default(),
        Err(e) => {
            tracing::error!(error = %e, item_id = %id, language = %lang, "failed to load translation");
            return render_server_error("Failed to save the translation.");
        }
    };
    let stored = translation::whole_words(&stored, &item.fields, definitions);
    let unseen = state
        .items()
        .unseen_words(&item, definitions, &user_ctx)
        .await;
    let mut fields = kept_values(&stored, definitions, &unseen);
    let mut format_errors = Vec::new();
    // A translated link keeps the original's address (or item) and tab setting; only its
    // title is the translator's, from the box named for it. Where each language
    // has its own address, it keeps this one's. An empty box says that the title
    // is not translated, unless it was empty: then it is as it was, a link that
    // says it has no title or one nobody translated.
    let link_boxes: Vec<(String, String, Part)> = definitions
        .iter()
        .filter(|f| matches!(f.field_type, trovato_sdk::types::FieldType::Link))
        .map(|f| {
            let title_box = link_title_name(&f.field_name);
            (f.field_name.clone(), title_box, Part::of(f))
        })
        .collect();
    for (name, title_box, part) in &link_boxes {
        // The form has no box for a link the translator may not view, nor for one
        // that has no title in the original: what the language has is kept.
        let untitled = link_title(item.fields.get(name)).is_empty();
        if (untitled || unseen.contains(name)) && !posted.contains(title_box) {
            if let Some(link) = stored.get(name) {
                fields.insert(name.clone(), link.clone());
            }
            continue;
        }
        let title = posted.get(title_box).unwrap_or_default().trim();
        let had = stored.get(name);
        let own = had.filter(|_| *part == Part::Whole);
        if title.is_empty() {
            let had_title = !link_title(had).trim().is_empty();
            match (had, part) {
                (Some(link), Part::Whole) => {
                    let mut link = link.clone();
                    if had_title && let Some(link) = link.as_object_mut() {
                        link.remove("title");
                    }
                    fields.insert(name.clone(), link);
                }
                (Some(link), Part::Title) if !had_title => {
                    fields.insert(name.clone(), link.clone());
                }
                _ => {}
            }
            continue;
        }
        let Some(original) = own.or_else(|| item.fields.get(name)).filter(|v| {
            v.get("uri").is_some() || crate::content::field_value::link_target(v).is_some()
        }) else {
            continue;
        };
        if title.chars().count() > crate::content::field_value::MAX_LINK_TITLE_LENGTH {
            format_errors.push(ValidationError::field(
                title_box,
                "The link title is too long.",
            ));
            continue;
        }
        let mut link = original.clone();
        link["title"] = serde_json::Value::String(title.to_string());
        fields.insert(name.clone(), link);
    }
    for (key, value) in &posted.0 {
        if key.starts_with('_')
            || key == "title"
            || key == SUBMIT_NAME
            || link_boxes.iter().any(|(_, b, _)| b == key)
        {
            continue;
        }
        if value.trim().is_empty() {
            // Empty as it was: a value that shows nothing in this language
            // goes on showing nothing.
            if let Some(empty) = stored.get(key).filter(|v| as_text(v).trim().is_empty()) {
                fields.insert(key.clone(), empty.clone());
            }
            continue;
        }
        let long_text = content_type.as_ref().and_then(|ct| {
            ct.fields.iter().find(|f| {
                &f.field_name == key
                    && matches!(f.field_type, trovato_sdk::types::FieldType::TextLong)
            })
        });
        let format = item
            .fields
            .get(key)
            .and_then(|v| v.get("format"))
            .and_then(serde_json::Value::as_str);
        let stored = match (long_text, format) {
            (Some(field), Some(format)) => {
                match crate::content::field_value::parse(field, value, Some(format), &permitted) {
                    Ok(Some(parsed)) => parsed,
                    Ok(None) => continue,
                    Err(e) => {
                        format_errors.push(e);
                        continue;
                    }
                }
            }
            _ => serde_json::Value::String(value.clone()),
        };
        fields.insert(key.clone(), stored);
    }
    if !format_errors.is_empty() {
        return Box::pin(render_translation_edit(
            &state,
            &session,
            &user,
            id,
            &lang,
            Some(&posted),
            &format_errors,
            None,
        ))
        .await;
    }
    if let Some(refusal) = refuse_in_stage(&state, &session, &user_ctx, id).await {
        return refusal;
    }
    let id_in = |name: &str| posted.get(name).and_then(|id| id.parse::<Uuid>().ok());
    let mut input = serde_json::json!({
        "id": id, "language": lang, "title": title, "fields": fields,
        "machine_draft": posted.get(MACHINE_DRAFT_NAME) == Some("1"),
        "source_revision_id": id_in(SOURCE_NAME), "seen_revision_id": id_in(SEEN_NAME),
        "seen_nothing": posted.contains(SEEN_NAME),
    });
    if let Some(chosen) = posted.get(STATE_NAME) {
        input["moderation_state"] = chosen.into();
    } else if posted.contains(PUBLISHED_BOX_NAME) {
        input["published"] = posted.contains(PUBLISHED_NAME).into();
    }
    // Boxed, as the draft above, to keep this handler small on the stack.
    let saved = super::web_tool::run(&state, user.id, "item_translation_save", input);
    let refused = match Box::pin(saved).await {
        Ok(saved) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            tracing::info!(item_id = %id, language = %lang, "translation saved");
            let msg = if saved["draft"] == true {
                "The {language} translation has been saved as a draft. What readers see has not \
                 changed."
            } else {
                "The {language} translation has been saved."
            };
            let msg = UiMessage::new(msg).arg("language", language_name(&state, &lang).await);
            flash::set(&session, flash::Level::Status, msg).await;
            return Redirect::to(&format!("/admin/content/{id}/translate/{lang}")).into_response();
        }
        Err(refused) => refused,
    };
    if matches!(refused, ToolError::NotFound { .. }) {
        return render_not_found();
    }
    let Some(errors) = super::web_tool::form_errors(&refused) else {
        tracing::error!(error = %refused, item_id = %id, language = %lang, "failed to save translation");
        return super::web_tool::failure(&refused, "Failed to save the translation.");
    };
    // Told of a draft they had not seen, whoever saves again has seen that one.
    let mut posted = posted;
    if let ToolError::Conflict {
        detail: Some(detail),
        ..
    } = &refused
        && let Some(told) = detail.get("seen_revision_id")
    {
        let told = told.as_str().unwrap_or(SEEN_NOTHING).to_string();
        posted.0.retain(|(name, _)| name != SEEN_NAME);
        posted.0.push((SEEN_NAME.to_string(), told));
    }
    Box::pin(render_translation_edit(
        &state,
        &session,
        &user,
        id,
        &lang,
        Some(&posted),
        &errors,
        None,
    ))
    .await
}

/// The texts of `item` a machine translation is asked for, with the form
/// field each fills: the title, then each `Text` and `TextLong` field that has
/// something in it. `item` is the item as the editor may see it, so a field they
/// may not view is not in it and is never sent to a provider.
fn texts_to_translate(
    item: &Item,
    content_type: Option<&trovato_sdk::types::ContentTypeDefinition>,
) -> Vec<(String, trovato_sdk::types::TextTranslateText)> {
    use trovato_sdk::types::{FieldType, TextTranslateText};

    let plain = |text: String| TextTranslateText {
        text,
        format: "plain".to_string(),
    };
    let mut out = Vec::new();
    if !item.title.trim().is_empty() {
        out.push(("title".to_string(), plain(item.title.clone())));
    }
    let fields = content_type.map(|ct| ct.fields.as_slice()).unwrap_or(&[]);
    for field in fields.iter().filter(|f| Part::of(f) != Part::Shared) {
        let long = match field.field_type {
            FieldType::Text { .. } => false,
            FieldType::TextLong => true,
            FieldType::Link => {
                let title = link_title(item.fields.get(&field.field_name));
                if !title.trim().is_empty() {
                    out.push((link_title_name(&field.field_name), plain(title)));
                }
                continue;
            }
            _ => continue,
        };
        let Some(value) = item.fields.get(&field.field_name) else {
            continue;
        };
        let text = as_text(value);
        if text.trim().is_empty() {
            continue;
        }
        // A long text stored with a text format other than plain text is
        // markup; the provider is told so it keeps the tags.
        let markup = long
            && value
                .get("format")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|f| f != crate::content::text_format::PLAIN_TEXT);
        out.push((
            field.field_name.clone(),
            TextTranslateText {
                text,
                format: if markup { "html" } else { "plain" }.to_string(),
            },
        ));
    }
    out
}

/// Prefill the form with a machine translation of the item: ask the chosen
/// provider and show the form again with its answer in the boxes. Nothing is
/// saved; the editor reviews the draft and saves it like any translation.
async fn prefill(
    state: &AppState,
    session: &Session,
    user: &User,
    user_ctx: &crate::tap::UserContext,
    id: Uuid,
    lang: &str,
    posted: PostedForm,
) -> Response {
    use crate::services::text_translate as slot;

    // The built in provider is the AI provider: it asks for `use ai`, as every
    // AI feature does, and its calls are charged to this editor.
    if slot::uses_ai(state) && !user_ctx.can("use ai") {
        return super::helpers::refusal_for(user_ctx, "Permission required: use ai")
            .into_response();
    }
    let form_state = match admin_form::check(
        state,
        session,
        user,
        &posted,
        TRANSLATION_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => {
            return Box::pin(render_translation_edit(
                state,
                session,
                user,
                id,
                lang,
                Some(&posted),
                &errors,
                None,
            ))
            .await;
        }
        Err(Err(response)) => return response,
    };
    drop(form_state);
    if !slot::available(state).await {
        return render_error("Machine translation is not set up for this site.");
    }

    // What the provider is sent is the item as this editor may see it, the
    // same filtered view the form shows beside each box.
    let Some(item) = seen_item(state, user_ctx, id).await else {
        return render_not_found();
    };
    let content_type = state.content_types().get(&item.item_type);
    let wanted = texts_to_translate(&item, content_type.as_ref());
    let texts: Vec<_> = wanted.iter().map(|(_, t)| t.clone()).collect();
    let draft = match slot::translate(state, user_ctx, &item.language, lang, &texts).await {
        Ok(draft) => draft,
        Err(e) => {
            let errors = [ValidationError::form(e.to_string())];
            return Box::pin(render_translation_edit(
                state,
                session,
                user,
                id,
                lang,
                Some(&posted),
                &errors,
                None,
            ))
            .await;
        }
    };

    // The posted form with each translated box replaced.
    let mut pairs = posted.0.clone();
    for ((name, _), translated) in wanted.iter().zip(&draft.texts) {
        match pairs.iter_mut().find(|(k, _)| k == name) {
            Some(pair) => pair.1 = translated.clone(),
            None => pairs.push((name.clone(), translated.clone())),
        }
    }
    let by = match &draft.model {
        Some(model) => format!("{} ({model})", draft.provider),
        None => draft.provider.clone(),
    };
    let posted = PostedForm(pairs);
    Box::pin(render_translation_edit(
        state,
        session,
        user,
        id,
        lang,
        Some(&posted),
        &[],
        Some(by),
    ))
    .await
}

/// A translation write in a stage to an item that is not the stage's own:
/// refused, with a message, because translations are not revisioned and the
/// write would change Live at once (B441: a stage never changes Live).
async fn refuse_in_stage(
    state: &AppState,
    session: &Session,
    user_ctx: &crate::tap::UserContext,
    id: Uuid,
) -> Option<Response> {
    // What cannot be read refuses, as a save meant for a stage must never
    // land on Live because a lookup failed.
    let message = match super::helpers::write_stage(state, user_ctx, session).await {
        Ok(None) => return None,
        Ok(Some(stage)) => match state.items().load_original(id).await {
            Ok(Some(item)) if item.stage_id == stage => return None,
            Ok(None) => return None,
            Ok(Some(_)) => {
                "Translations are not saved in a stage: switch to Live to change this item's translations."
            }
            Err(e) => {
                tracing::error!(error = %e, item_id = %id, "loading the item to translate failed");
                "The item could not be read; nothing was saved."
            }
        },
        Err(e) => match e.downcast_ref::<super::helpers::StageWriteRefused>() {
            Some(refused) => refused.0,
            None => {
                tracing::error!(error = %e, item_id = %id, "the stage of a save could not be read");
                "The stage you are working in could not be read; nothing was saved."
            }
        },
    };
    flash::set(session, flash::Level::Warning, message.to_string()).await;
    Some(Redirect::to(&format!("/admin/content/{id}/translate")).into_response())
}

/// Remove a translation.
///
/// POST /admin/content/{id}/translate/{lang}/delete, from the translation
/// screen's remove form once the confirmation page has asked.
async fn translation_delete(
    State(state): State<AppState>,
    session: Session,
    Path((id, lang)): Path<(Uuid, String)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    // Removing a translation is a write to the item.
    let (user, user_ctx, _) = match opened(&state, &session, id).await {
        Ok(opened) => opened,
        Err(refusal) => return refusal,
    };

    let form_state = match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        TRANSLATION_DELETE_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return super::admin_form::refused(&errors),
        Err(Err(response)) => return response,
    };

    if let Some(refusal) = refuse_in_stage(&state, &session, &user_ctx, id).await {
        return refusal;
    }
    let input = serde_json::json!({ "id": id, "language": lang });
    let removed = super::web_tool::run(&state, user.id, "item_translation_remove", input);
    match Box::pin(removed).await {
        Ok(done) => {
            let removed = done["removed"] == true;
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            let msg = if removed {
                "The {language} translation has been removed from the site. Its words are kept: \
                 open it and save it to bring it back."
            } else {
                "There was no {language} translation to remove."
            };
            let msg = UiMessage::new(msg).arg("language", language_name(&state, &lang).await);
            tracing::info!(item_id = %id, language = %lang, removed, "translation delete");
            flash::set(&session, flash::Level::Status, msg).await;
            Redirect::to(&format!("/admin/content/{id}/translate")).into_response()
        }
        Err(e @ (ToolError::NotFound { .. } | ToolError::Forbidden { .. })) => {
            super::web_tool::refusal(&e, "You may not take this translation off the site.")
        }
        Err(e) => {
            tracing::error!(error = %e, item_id = %id, language = %lang, "failed to delete translation");
            super::web_tool::failure(&e, "Failed to remove the translation.")
        }
    }
}

/// The name of language `lang`, or its code when it has none.
async fn language_name(state: &AppState, lang: &str) -> String {
    let mut names = crate::models::Language::names(state.db()).await;
    names.remove(lang).unwrap_or_else(|| lang.to_string())
}

/// The tabs of one language's screens: its words, and their versions.
fn language_tasks(path: &str, revisions: bool) -> serde_json::Value {
    serde_json::json!([
        { "title": "Translate", "path": path, "active": !revisions },
        { "title": "Revisions", "path": format!("{path}/revisions"), "active": revisions },
    ])
}

/// Item `id` as it is stored, and what changed on it since each of its
/// translations was written ([`crate::content::ItemService::original_changes`]).
async fn original_changes(
    state: &AppState,
    id: Uuid,
    user_ctx: &UserContext,
) -> Result<(Item, std::collections::HashMap<String, OriginalChange>), Response> {
    let failed = |e: anyhow::Error| {
        tracing::error!(error = %e, item_id = %id, "failed to compare a translation's original");
        render_server_error("Failed to load translations")
    };
    let original = state.items().load(id).await.map_err(failed)?;
    let original = original.ok_or_else(render_not_found)?;
    let changes = Box::pin(state.items().original_changes(&original, user_ctx)).await;
    changes.map(|c| (original, c)).map_err(failed)
}

/// `change`, of `original`, as the note shows it (`admin/macros/translation.html`).
/// The comparison is offered to who may read the original's versions.
async fn change_shown(
    state: &AppState,
    original: &Item,
    change: &OriginalChange,
    user_ctx: &UserContext,
) -> serde_json::Value {
    let items = state.items();
    // The form of content asks for the permission by name, its save for the
    // right to translate this item.
    let advice = if !translation_home::may_open(state, user_ctx, original).await
        || !items.may_translate(original, user_ctx).await
    {
        None
    } else if change.settled_by_save {
        Some("save")
    } else {
        Some("others")
    };
    let may_read = change.kept
        && items
            .may_read_revisions(original, user_ctx)
            .await
            .unwrap_or(false);
    let compare = original
        .current_revision_id
        .filter(|_| may_read)
        .map(|now| {
            let (id, then) = (original.id, change.source);
            format!("/item/{id}/revisions/compare?from={then}&to={now}")
        });
    let definitions = items.field_definitions(&original.item_type);
    serde_json::json!({
        "title": change.title,
        "fields": field_labels(&definitions, &change.fields),
        "kept": change.kept,
        "compare": compare,
        "advice": advice,
    })
}

/// The page that refuses a language's history.
fn history_refused(refusal: RevisionAccess, id: Uuid, forbidden: &str) -> Response {
    match refusal {
        RevisionAccess::NotFound => render_not_found(),
        RevisionAccess::Forbidden => render_forbidden(forbidden),
        RevisionAccess::Failed(e) => {
            tracing::error!(error = %e, item_id = %id, "failed to load a translation's versions");
            render_server_error("Failed to load revisions")
        }
    }
}

/// The versions of item `id` in `lang` that a page asks for, for the session's
/// user, with what is said of each; or the response that refuses them.
///
/// Every screen of a language's history starts here:
/// [`crate::content::ItemService::load_translation_history`] asks everything of
/// the item that is translated.
async fn language_history(
    state: &AppState,
    session: &Session,
    id: Uuid,
    lang: &str,
    which: RevisionSelection<'_>,
) -> Result<(UserContext, History, Vec<TranslationVersion>), Response> {
    let account = require_login(state, session).await?;
    let user_ctx = super::helpers::admin_user_context(state, &account).await;
    let loaded = Box::pin(
        state
            .items()
            .load_translation_history(id, lang, which, &user_ctx),
    )
    .await
    .map_err(|refusal| {
        history_refused(
            refusal,
            id,
            "You do not have permission to translate this item.",
        )
    })?;
    let home = Home::of(state, &user_ctx, &loaded.original).await;
    let base = format!("/admin/content/{id}/translate/{lang}");
    let history = History {
        nav: home.place(&base),
        may_open: translation_home::may_open(state, &user_ctx, &loaded.original).await,
        base,
        current: loaded.current,
        waiting: loaded.waiting,
        revisions: loaded.versions.iter().map(|v| v.revision.clone()).collect(),
        item: loaded.original,
        language: Some((lang.to_string(), language_name(state, lang).await)),
    };
    Ok((user_ctx, history, loaded.versions))
}

/// The labels of what going back to `version` leaves in it, if it leaves
/// anything.
fn left_in(state: &AppState, item: &Item, version: &TranslationVersion) -> Option<String> {
    let definitions = state.items().field_definitions(&item.item_type);
    (!version.left_behind.is_empty()).then(|| field_labels(&definitions, &version.left_behind))
}

/// The versions of one language of an item: the item's own list of revisions
/// ([`item::history_page`]), of this language.
///
/// GET /admin/content/{id}/translate/{lang}/revisions
async fn translation_revisions(
    State(state): State<AppState>,
    session: Session,
    PageId((id, lang)): PageId<(Uuid, String)>,
) -> Response {
    let (user_ctx, history, versions) =
        match language_history(&state, &session, id, &lang, RevisionSelection::All).await {
            Ok(loaded) => loaded,
            Err(refusal) => return refusal,
        };
    let mut offers = Offers {
        // Whoever reads this history may write in the language.
        revert: true,
        ..Default::default()
    };
    for version in &versions {
        if let Some(left) = left_in(&state, &history.item, version) {
            let note = serde_json::json!({ "left_behind": left });
            offers.notes.insert(version.revision.id, note);
        }
    }
    let mut changes = match original_changes(&state, id, &user_ctx).await {
        Ok((_, changes)) => changes,
        Err(refusal) => return refusal,
    };
    let mut more = tera::Context::new();
    if let Some(change) = changes.remove(&lang) {
        let shown = change_shown(&state, &history.item, &change, &user_ctx).await;
        more.insert("original_change", &shown);
    }
    if history.may_open {
        more.insert("local_tasks", &language_tasks(&history.base, true));
    }
    Box::pin(item::history_page(
        &state,
        &session,
        &user_ctx,
        &history,
        &offers,
        Some(more),
    ))
    .await
}

/// One version of a language, over the original as it is now.
///
/// GET /admin/content/{id}/translate/{lang}/revisions/{rev_id}
async fn translation_revision(
    State(state): State<AppState>,
    session: Session,
    PageId((id, lang, rev_id)): PageId<(Uuid, String, Uuid)>,
) -> Response {
    let which = RevisionSelection::Ids(std::slice::from_ref(&rev_id));
    let (user_ctx, history, versions) =
        match language_history(&state, &session, id, &lang, which).await {
            Ok(loaded) => loaded,
            Err(refusal) => return refusal,
        };
    let Some(version) = versions.first() else {
        return render_not_found();
    };
    let left = left_in(&state, &history.item, version);
    let page = Some(&version.page);
    Box::pin(item::version_page(&state, &user_ctx, &history, page, left)).await
}

/// Two versions of a language, field by field.
///
/// GET /admin/content/{id}/translate/{lang}/revisions/compare?from=...&to=...
async fn translation_compare(
    State(state): State<AppState>,
    session: Session,
    PageId((id, lang)): PageId<(Uuid, String)>,
    Query(query): Query<CompareQuery>,
) -> Response {
    let ids = [query.from, query.to];
    let which = RevisionSelection::Ids(&ids);
    match language_history(&state, &session, id, &lang, which).await {
        Ok((user_ctx, history, _)) => {
            Box::pin(item::comparison_page(&state, &user_ctx, &history)).await
        }
        Err(refusal) => refusal,
    }
}

/// Go back to a version of a language, from the list's revert form.
///
/// POST /admin/content/{id}/translate/{lang}/revert/{rev_id}
async fn translation_revert(
    State(state): State<AppState>,
    session: Session,
    PageId((id, lang, rev_id)): PageId<(Uuid, String, Uuid)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let which = RevisionSelection::Ids(std::slice::from_ref(&rev_id));
    let (user_ctx, history, _) = match language_history(&state, &session, id, &lang, which).await {
        Ok(loaded) => loaded,
        Err(refusal) => return refusal,
    };
    let checked =
        item::check_revision_form(&state, &session, &user_ctx, &posted, item::REVERT_FORM_ID);
    let form_state = match checked.await {
        Ok(form_state) => form_state,
        Err(refusal) => return refusal,
    };
    if let Some(refusal) = refuse_in_stage(&state, &session, &user_ctx, id).await {
        return refusal;
    }
    let input = serde_json::json!({ "id": id, "language": lang, "revision_id": rev_id });
    let run = super::web_tool::run(&state, user_ctx.id, "item_translation_revert", input);
    let done = match Box::pin(run).await {
        Ok(done) => done,
        Err(e) => {
            return super::web_tool::refusal(
                &e,
                "You may not go back to this version: it has a value you may not change, or was \
                 in a state you may not bring back.",
            );
        }
    };
    item::revision_form_submitted(&state, &user_ctx, &form_state, &posted).await;
    let name = language_name(&state, &lang).await;
    let msg = if done["changed"] == true && done["draft"] == true {
        "The words of an earlier version of the {language} translation are a draft now. What \
         readers see has not changed."
    } else if done["changed"] == true {
        "The {language} translation has gone back to an earlier version."
    } else if done["same"] == true {
        "The {language} translation has these words already."
    } else {
        "The {language} translation stays as it is: what is different in that version cannot come \
         back."
    };
    flash::set(
        &session,
        flash::Level::Status,
        UiMessage::new(msg).arg("language", name),
    )
    .await;
    Redirect::to(&format!("{}/revisions", history.base)).into_response()
}

/// What Delete for good would take, for the session's user who may delete the
/// item, or the response that refuses it.
async fn language_deletion(
    state: &AppState,
    session: &Session,
    id: Uuid,
    lang: &str,
) -> Result<(User, UserContext, TranslationDeletion), Response> {
    let account = require_login(state, session).await?;
    let user_ctx = super::helpers::admin_user_context(state, &account).await;
    let found = state
        .items()
        .translation_deletion(id, lang, &user_ctx)
        .await;
    let deletion = found.map_err(|refusal| {
        history_refused(
            refusal,
            id,
            "You do not have permission to delete this item.",
        )
    })?;
    Ok((account, user_ctx, deletion))
}

/// Ask before a language is deleted for good: how many versions go, and which
/// stages hold one.
///
/// GET /admin/content/{id}/translate/{lang}/delete-for-good
async fn delete_for_good_page(
    State(state): State<AppState>,
    session: Session,
    PageId((id, lang)): PageId<(Uuid, String)>,
) -> Response {
    match language_deletion(&state, &session, id, &lang).await {
        Ok((account, user_ctx, deletion)) => {
            render_delete_for_good(&state, &session, &account, &user_ctx, &lang, &deletion, &[])
                .await
        }
        Err(refusal) => refusal,
    }
}

async fn render_delete_for_good(
    state: &AppState,
    session: &Session,
    account: &User,
    user_ctx: &UserContext,
    lang: &str,
    deletion: &TranslationDeletion,
    errors: &[ValidationError],
) -> Response {
    let id = deletion.original.id;
    let path = format!("/admin/content/{id}/translate/{lang}/delete-for-good");
    let told = |value: String| FormElement::hidden().default_value(value).weight(0);
    let form = crate::form::Form::new(DELETE_FOR_GOOD_FORM_ID)
        .action(path.clone())
        .element(NEWEST_NAME, told(deletion.newest.to_string()))
        .element(VERSIONS_NAME, told(deletion.versions.to_string()))
        .element(
            SUBMIT_NAME,
            FormElement::submit("Delete for good")
                .attribute("class", "button--danger")
                .weight(10),
        );
    let form_html = match admin_form::render(state, session, account, form, errors).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let home = Home::of(state, user_ctx, &deletion.original).await;
    let mut context = tera::Context::new();
    context.insert("path", &home.place(&path));
    context.insert("item_id", &id);
    context.insert("item_title", &deletion.original.title);
    context.insert("language", lang);
    context.insert("language_name", &language_name(state, lang).await);
    context.insert("versions", &deletion.versions);
    context.insert("published", &deletion.published);
    context.insert("stages", &deletion.stages);
    context.insert("form", &form_html);
    render_admin_template(
        state,
        user_ctx,
        "admin/content-translate-delete.html",
        context,
    )
    .await
}

/// Delete one language of an item for good, with every version of it.
///
/// POST /admin/content/{id}/translate/{lang}/delete-for-good, from the page that
/// asks. With other versions than those the page counted, nothing is deleted, and
/// it asks again (409).
async fn delete_for_good(
    State(state): State<AppState>,
    session: Session,
    PageId((id, lang)): PageId<(Uuid, String)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let (account, user_ctx, deletion) = match language_deletion(&state, &session, id, &lang).await {
        Ok(found) => found,
        Err(refusal) => return refusal,
    };
    let checked = admin_form::check(
        &state,
        &session,
        &account,
        &posted,
        DELETE_FOR_GOOD_FORM_ID,
        Vec::new(),
    );
    let form_state = match checked.await {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return admin_form::refused(&errors),
        Err(Err(response)) => return response,
    };
    if let Some(refusal) = refuse_in_stage(&state, &session, &user_ctx, id).await {
        return refusal;
    }
    let newest: Option<Uuid> = posted.get(NEWEST_NAME).and_then(|id| id.parse().ok());
    let versions: Option<i64> = posted.get(VERSIONS_NAME).and_then(|n| n.parse().ok());
    let input = serde_json::json!({
        "id": id,
        "language": lang,
        "newest": newest,
        "versions": versions,
    });
    let run = super::web_tool::run(&state, user_ctx.id, "item_translation_delete", input);
    match Box::pin(run).await {
        Ok(_) => {
            admin_form::submitted(&state, &account, &form_state, &posted).await;
            let may_open = translation_home::may_open(&state, &user_ctx, &deletion.original).await;
            let msg = UiMessage::new(
                "The {language} translation of {title} has been deleted, with all its versions.",
            )
            .arg("language", language_name(&state, &lang).await)
            .arg("title", deletion.original.title);
            flash::set(&session, flash::Level::Status, msg).await;
            let to = if may_open {
                translation_home::languages_path(id)
            } else {
                super::helpers::item_landing(&state, &user_ctx, id).await
            };
            Redirect::to(&to).into_response()
        }
        Err(crate::tools::ToolError::Conflict { .. }) => {
            // What there is now, which is not what the page said.
            let (account, user_ctx, deletion) =
                match language_deletion(&state, &session, id, &lang).await {
                    Ok(found) => found,
                    Err(refusal) => return refusal,
                };
            let errors = [ValidationError::form(
                "The translation has other versions than this page showed, so nothing was deleted. \
                 Look again at what would go.",
            )];
            let mut page = render_delete_for_good(
                &state, &session, &account, &user_ctx, &lang, &deletion, &errors,
            )
            .await;
            if page.status().is_success() {
                *page.status_mut() = StatusCode::CONFLICT;
            }
            page
        }
        Err(e) => super::web_tool::refusal(&e, "You may not delete this translation."),
    }
}
