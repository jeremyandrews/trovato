//! Admin routes for content translation management.
//!
//! Provides a side-by-side translation UI for translating content items
//! into different languages.

use super::flash;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use tower_sessions::Session;
use uuid::Uuid;

use crate::content::TranslationRefused;
use crate::content::submission::PostedForm;
use crate::content::translation::{self, Part};
use crate::form::{FormElement, ValidationError};
use crate::i18n::UiMessage;
use crate::models::{Item, User};
use crate::state::AppState;

use super::admin_form;
use super::helpers::{
    render_admin_template, render_error, render_not_found, render_server_error, require_permission,
};

/// The form that writes one language's translation of an item.
const TRANSLATION_FORM_ID: &str = "content_translation_form";

/// The form that removes one language's translation of an item.
const TRANSLATION_DELETE_FORM_ID: &str = "content_translation_delete_form";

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

/// What the usage and the form call the action.
const PREFILL_LABEL: &str = "Prefill with machine translation";

/// Create the content translation admin router.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/admin/content/{id}/translate", get(translation_list))
        .route(
            "/admin/content/{id}/translate/{lang}",
            get(translation_edit).post(translation_save),
        )
        .route(
            "/admin/content/{id}/translate/{lang}/delete",
            post(translation_delete),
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
/// Each field's hint is its original text. That is a value the form templates
/// cannot put into their words, so `original` translates the hint here.
fn translation_form(
    item: &Item,
    lang: &str,
    content_type: Option<&trovato_sdk::types::ContentTypeDefinition>,
    values: &std::collections::HashMap<String, String>,
    original: &dyn Fn(UiMessage) -> String,
    may_use: &dyn Fn(&str) -> bool,
    offer_prefill: bool,
    machine_draft: bool,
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
    let fields = content_type.map(|ct| ct.fields.as_slice()).unwrap_or(&[]);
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
    // Save is first in the page, so Enter in a text box saves rather than
    // asks a provider.
    form = form
        .element(
            MACHINE_DRAFT_NAME,
            FormElement::hidden()
                .default_value(if machine_draft { "1" } else { "0" })
                .weight(999),
        )
        .element(
            SUBMIT_NAME,
            FormElement::submit("Save translation").weight(1000),
        );
    if offer_prefill {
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
/// for: a save of the form keeps them.
fn kept_values(
    words: &serde_json::Value,
    fields: &[trovato_sdk::types::FieldDefinition],
) -> serde_json::Map<String, serde_json::Value> {
    use trovato_sdk::types::FieldType;
    let asked = |field: &&trovato_sdk::types::FieldDefinition| {
        matches!(
            field.field_type,
            FieldType::Text { .. } | FieldType::TextLong | FieldType::Link
        )
    };
    let mut kept = words.as_object().cloned().unwrap_or_default();
    for field in fields.iter().filter(asked) {
        kept.remove(&field.field_name);
    }
    kept
}

/// The form that removes the `lang` translation of item `id`. It asks first
/// on the confirmation page (routes::admin_confirm), with the question and
/// button its hidden fields carry, already translated.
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
            FormElement::hidden().default_value(label).weight(1),
        )
        .element(
            SUBMIT_NAME,
            FormElement::submit("Remove this translation")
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
    let user = match require_permission(&state, &session, "translate content").await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };

    // `translate content` says this user translates; it does not say *what*.
    // The seam decides that, and drops the fields they may not see before the
    // item reaches the template context.
    let user_ctx = super::helpers::admin_user_context(&state, &user).await;
    let Some(item) = state
        .items()
        .load_for_view_filtered(id, &user_ctx, "view")
        .await
        .ok()
        .flatten()
    else {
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

    let removed = match state.items().removed_languages(id).await {
        Ok(languages) => languages,
        Err(e) => {
            tracing::error!(error = %e, item_id = %id, "failed to list removed translations");
            return render_server_error("Failed to load translations");
        }
    };

    let mut context = tera::Context::new();
    context.insert("item", &item);
    context.insert("languages", languages);
    context.insert("removed", &removed);
    context.insert("default_language", default_lang);
    context.insert("translations", &translations);
    // The languages by name (Spanish, not es), as the language admin names them.
    let language_names: std::collections::BTreeMap<String, String> =
        crate::models::Language::list_all(state.db())
            .await
            .unwrap_or_default()
            .into_iter()
            .map(|l| (l.id, l.label))
            .collect();
    context.insert("language_names", &language_names);
    context.insert("item_id", &id.to_string());
    // `page--admin.html` reads `path` to mark the active admin menu entry.
    context.insert("path", &format!("/admin/content/{id}/translate"));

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
    let user = match require_permission(&state, &session, "translate content").await {
        Ok(user) => user,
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
    let Some(item) = state
        .items()
        .load_for_view_filtered(id, &user_ctx, "view")
        .await
        .ok()
        .flatten()
    else {
        return render_not_found();
    };

    // Check language is valid
    if !state.known_languages().iter().any(|l| l == lang) {
        return render_not_found();
    }

    // Load existing translation if any, or the words of one that was removed:
    // saving them puts the translation back.
    let translation = state
        .items()
        .load_translation(id, lang)
        .await
        .ok()
        .flatten();
    let removed = match &translation {
        Some(_) => None,
        None => state
            .items()
            .removed_translation(id, lang)
            .await
            .ok()
            .flatten(),
    };

    // The translatable fields come from the item's content type, so the form
    // renders whatever that type declares rather than a fixed pair of boxes.
    let content_type = state.content_types().get(&item.item_type);
    let definitions = content_type.as_ref().map_or(&[][..], |ct| &ct.fields);

    // What the fields show: what was posted, when it is shown again, or else
    // the stored translation.
    let stored = translation.as_ref().or(removed.as_ref());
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
                        .map(|(k, v)| (k.clone(), as_text(v)))
                        .collect()
                })
                .unwrap_or_default();
            values.insert("title".to_string(), t.title.clone());
            for field in definitions {
                if matches!(field.field_type, trovato_sdk::types::FieldType::Link) {
                    let title = link_title(words.get(&field.field_name));
                    values.insert(link_title_name(&field.field_name), title);
                }
            }
            values
        }
        (None, None) => std::collections::HashMap::new(),
    };

    let path = format!("/admin/content/{id}/translate/{lang}");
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
            None => state.items().is_machine_draft(id, lang).await,
        };
    let permitted_formats = crate::content::submission::permitted_text_formats(&user_ctx);
    let form = translation_form(
        &item,
        lang,
        content_type.as_ref(),
        &values,
        &translated,
        &|format| permitted_formats.iter().any(|f| f == format),
        offer_prefill,
        machine_draft,
    );
    let form_html = match admin_form::render(state, session, user, form, errors).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let delete_form_html = if translation.is_some() {
        let form = delete_form_for(
            id,
            lang,
            translated(
                UiMessage::new(
                    "Remove the {language} translation from the site? Readers get the original \
                     instead. Its words are kept, and saving them here again brings it back.",
                )
                .arg("language", lang),
            ),
            translated(UiMessage::new("Remove the {language} translation").arg("language", lang)),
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
    context.insert("language", lang);
    context.insert("default_language", &state.default_language());
    context.insert("translation", &translation);
    context.insert("removed", &removed.is_some());
    context.insert("item_id", &id.to_string());
    context.insert("form", &form_html);
    context.insert("machine_note", &machine_note);
    context.insert("machine_draft", &machine_draft);
    context.insert("delete_form", &delete_form_html);
    // `page--admin.html` reads `path` to mark the active admin menu entry.
    context.insert("path", &path);

    render_admin_template(
        state,
        &user_ctx,
        "admin/content-translate-edit.html",
        context,
    )
    .await
}

/// The item a translator writes a translation of, or removes one from: an
/// item that exists and that this translator may view. Any other is a 404,
/// the refusal a missing item produces.
async fn translatable_item(
    state: &AppState,
    user_ctx: &crate::tap::UserContext,
    id: Uuid,
) -> Result<Item, Response> {
    let Some(item) = state.items().load_shown(id).await.ok().flatten() else {
        return Err(render_not_found());
    };
    if !state
        .items()
        .check_access(&item, "view", user_ctx)
        .await
        .unwrap_or(false)
    {
        return Err(render_not_found());
    }
    Ok(item)
}

/// Save a translation for one language.
///
/// POST /admin/content/{id}/translate/{lang}
///
/// The words are written by [`crate::content::ItemService::translate_marked`],
/// the write every other caller makes.
async fn translation_save(
    State(state): State<AppState>,
    session: Session,
    Path((id, lang)): Path<(Uuid, String)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_permission(&state, &session, "translate content").await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };

    // The user, so the save can refuse a translated value for a field this
    // user may not edit: a translation writes field values like any other save.
    let user_ctx = super::helpers::admin_user_context(&state, &user).await;

    // An item this translator may not view is not one they may write a
    // translation onto, and the refusal is the one a missing item produces.
    let item = match translatable_item(&state, &user_ctx, id).await {
        Ok(item) => item,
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
    let content_type = state.content_types().get(&item.item_type);
    let permitted = crate::content::submission::permitted_text_formats(&user_ctx);
    let definitions = content_type.as_ref().map_or(&[][..], |ct| &ct.fields);
    // What this language has that the form does not ask for stays, and so do
    // the words of a translation that was removed: this save brings it back.
    let stored = match state.items().load_translation(id, &lang).await {
        Ok(None) => state.items().removed_translation(id, &lang).await,
        found => found,
    };
    let stored = match stored {
        Ok(stored) => stored.map(|t| t.fields).unwrap_or_default(),
        Err(e) => {
            tracing::error!(error = %e, item_id = %id, language = %lang, "failed to load translation");
            return render_server_error("Failed to save the translation.");
        }
    };
    let stored = translation::whole_words(&stored, &item.fields, definitions);
    let mut fields = kept_values(&stored, definitions);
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
    let fields = serde_json::Value::Object(fields);

    if let Some(refusal) = refuse_in_stage(&state, &session, &user_ctx, id).await {
        return refusal;
    }
    // Through the service's translation write, the one `item-api` uses: it
    // decides the write again, drops the item from the cache and fires
    // `tap_item_update`, so a translation is an edit wherever it comes from.
    // Boxed, as the draft above, to keep this handler small on the stack.
    match Box::pin(state.items().translate_marked(
        id,
        &lang,
        &title,
        &fields,
        posted.get(MACHINE_DRAFT_NAME) == Some("1"),
        posted.get(SOURCE_NAME).and_then(|id| id.parse().ok()),
        &user_ctx,
    ))
    .await
    {
        Ok(_) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            tracing::info!(item_id = %id, language = %lang, "translation saved");
            let msg = format!("The {lang} translation has been saved.");
            flash::set(&session, flash::Level::Status, msg).await;
            Redirect::to(&format!("/admin/content/{id}/translate/{lang}")).into_response()
        }
        Err(e) if e.downcast_ref::<TranslationRefused>().is_some() => render_not_found(),
        Err(e) if write_refusal(&e).is_some() => {
            let errors = write_refusal(&e).unwrap_or_default();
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
        Err(e) => {
            tracing::error!(error = %e, item_id = %id, language = %lang, "failed to save translation");
            render_server_error("Failed to save the translation.")
        }
    }
}

/// What the translator is told of a save the service refused: a value the field
/// does not take, beside its box, or a value they may not change. `None` for a
/// failure.
fn write_refusal(e: &anyhow::Error) -> Option<Vec<ValidationError>> {
    if let Some(crate::content::InvalidFieldValues(refused)) = e.downcast_ref() {
        let errors = refused.iter();
        return Some(
            errors
                .map(|e| ValidationError::field(&e.field, e.message.clone()))
                .collect(),
        );
    }
    let denied = e.downcast_ref::<crate::content::WriteDenied>()?;
    Some(vec![ValidationError::form(denied.to_string())])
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
    let Some(item) = state
        .items()
        .load_for_view_filtered(id, user_ctx, "view")
        .await
        .ok()
        .flatten()
    else {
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
        Ok(Some(stage)) => match state.items().load_shown(id).await {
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
    let user = match require_permission(&state, &session, "translate content").await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };

    // The item is loaded for one reason: to ask the seam about it. Removing a
    // translation is a write to an item, and an item this translator may not
    // view is not theirs to write to.
    let user_ctx = super::helpers::admin_user_context(&state, &user).await;
    if let Err(refusal) = translatable_item(&state, &user_ctx, id).await {
        return refusal;
    }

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
    match state
        .items()
        .withdraw_translation(id, &lang, &user_ctx)
        .await
    {
        Ok(removed) => {
            admin_form::submitted(&state, &user, &form_state, &posted).await;
            let msg = if removed {
                format!(
                    "The {lang} translation has been removed from the site. Its words are kept: open \
                     it and save it to bring it back."
                )
            } else {
                format!("There was no {lang} translation to remove.")
            };
            tracing::info!(item_id = %id, language = %lang, removed, "translation delete");
            flash::set(&session, flash::Level::Status, msg).await;
            Redirect::to(&format!("/admin/content/{id}/translate")).into_response()
        }
        Err(e) if e.downcast_ref::<TranslationRefused>().is_some() => render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, item_id = %id, language = %lang, "failed to delete translation");
            render_server_error("Failed to remove the translation.")
        }
    }
}
