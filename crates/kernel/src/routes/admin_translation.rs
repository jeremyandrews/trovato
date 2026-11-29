//! Admin routes for content translation management.
//!
//! Provides a side-by-side translation UI for translating content items
//! into different languages.

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form, Router};
use tower_sessions::Session;
use uuid::Uuid;

use crate::content::TranslationRefused;
use crate::content::submission::PostedForm;
use crate::form::{FormElement, ValidationError};
use crate::models::User;
use crate::state::AppState;

use super::admin_form::{self, ROW_FORM_ID, RowForm};
use super::helpers::{
    render_admin_template, render_not_found, render_server_error, require_permission,
};

/// The form that writes one language's translation of an item.
const TRANSLATION_FORM_ID: &str = "content_translation_form";

/// Session key for flash messages on the translation screens.
const TRANSLATION_FLASH_KEY: &str = "translation_admin_flash";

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

    let flash: Option<String> = session.get(TRANSLATION_FLASH_KEY).await.ok().flatten();
    if flash.is_some()
        && let Err(e) = session.remove::<String>(TRANSLATION_FLASH_KEY).await
    {
        tracing::warn!(error = %e, "failed to clear flash message");
    }

    let mut context = tera::Context::new();
    context.insert("item", &item);
    context.insert("languages", languages);
    context.insert("default_language", default_lang);
    context.insert("translations", &translations);
    context.insert("item_id", &id.to_string());
    context.insert("flash", &flash);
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
    translation_page(&state, &session, &user, id, &lang, None, &[]).await
}

/// The translatable fields of `content_type`: its `Text` and `TextLong`
/// fields, with whether each is long. A boolean, a date, a file reference or
/// a record reference is the same value in every language, and offering a
/// second copy of one per language invites them to drift apart with nothing
/// to reconcile them.
fn translatable_fields(
    content_type: Option<&trovato_sdk::types::ContentTypeDefinition>,
) -> Vec<(&trovato_sdk::types::FieldDefinition, bool)> {
    use trovato_sdk::types::FieldType;
    content_type
        .map(|ct| {
            ct.fields
                .iter()
                .filter_map(|field| match field.field_type {
                    FieldType::Text { .. } => Some((field, false)),
                    FieldType::TextLong => Some((field, true)),
                    _ => None,
                })
                .collect()
        })
        .unwrap_or_default()
}

/// The text of `value` for a form field: a string as it is, anything else
/// empty.
fn text_of(value: Option<&serde_json::Value>) -> String {
    value
        .and_then(serde_json::Value::as_str)
        .unwrap_or_default()
        .to_string()
}

/// The page that edits the `lang` translation of item `id`: the form, filled
/// from `posted` when it is shown again with `errors`, else from the saved
/// translation, and the button that removes the translation.
async fn translation_page(
    state: &AppState,
    session: &Session,
    user: &User,
    id: Uuid,
    lang: &str,
    posted: Option<&PostedForm>,
    errors: &[ValidationError],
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

    // Load existing translation if any
    let translation = state
        .items()
        .load_translation(id, lang)
        .await
        .ok()
        .flatten();

    // The translatable fields come from the item's content type, so the form
    // renders whatever that type declares rather than a fixed pair of boxes.
    // A type that has gone away leaves the title, which is always
    // translatable because it is a column.
    let content_type = state.content_types().get(&item.item_type);

    // One column: each field is labelled with its name, and its original
    // text is the field's hint, so a translator hears or reads the source on
    // the field itself. The hints carry the original, so they are translated
    // here.
    let text = super::admin_nav::AdminText::for_page(state, &user_ctx, "/admin/").await;
    let original_hint = |original: &str| {
        if original.is_empty() {
            text.text("The original is empty.", &[])
        } else {
            text.text("Original: {text}", &[("text", original)])
        }
    };
    let value_of = |name: &str, saved: String| match posted {
        Some(posted) => posted.get(name).unwrap_or_default().to_string(),
        None => saved,
    };
    let saved_title = translation
        .as_ref()
        .map(|t| t.title.clone())
        .unwrap_or_default();
    let mut form = crate::form::Form::new(TRANSLATION_FORM_ID)
        .action(format!("/admin/content/{id}/translate/{lang}"))
        .element(
            "title",
            FormElement::textfield()
                .title("Title")
                .description(original_hint(&item.title))
                .default_value(value_of("title", saved_title))
                .required()
                .weight(0),
        );
    for (weight, (field, long)) in translatable_fields(content_type.as_ref())
        .into_iter()
        .enumerate()
    {
        let saved = text_of(
            translation
                .as_ref()
                .and_then(|t| t.fields.get(&field.field_name)),
        );
        let original = text_of(item.fields.get(&field.field_name));
        let element = if long {
            FormElement::textarea(6)
        } else {
            FormElement::textfield()
        };
        form = form.element(
            field.field_name.clone(),
            element
                .title(field.label.clone())
                .description(original_hint(&original))
                .default_value(value_of(&field.field_name, saved))
                .weight(i32::try_from(weight).unwrap_or(i32::MAX - 1) + 1),
        );
    }
    form = form.element(
        "op",
        FormElement::submit("Save translation").weight(i32::MAX),
    );
    let form = match admin_form::render(state, session, user, form, errors).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    // The button that removes the translation asks first.
    let remove = if translation.is_some() {
        let row = RowForm::delete(
            format!("/admin/content/{id}/translate/{lang}/delete"),
            text.text("Remove this translation", &[]),
            text.text(
                "Remove the {language} translation? This cannot be undone.",
                &[("language", lang)],
            ),
        )
        .class("button button--danger");
        match admin_form::row_forms(state, session, user, vec![row]).await {
            Ok(mut forms) => forms.pop().unwrap_or_default(),
            Err(response) => return response,
        }
    } else {
        String::new()
    };

    let flash: Option<String> = session.get(TRANSLATION_FLASH_KEY).await.ok().flatten();
    if flash.is_some()
        && let Err(e) = session.remove::<String>(TRANSLATION_FLASH_KEY).await
    {
        tracing::warn!(error = %e, "failed to clear flash message");
    }

    let mut context = tera::Context::new();
    context.insert("item", &item);
    context.insert("language", lang);
    context.insert("default_language", &state.default_language());
    context.insert("translation", &translation);
    context.insert("item_id", &id.to_string());
    context.insert("form", &form);
    context.insert("remove_form", &remove);
    context.insert("flash", &flash);
    // `page--admin.html` reads `path` to mark the active admin menu entry.
    context.insert("path", &format!("/admin/content/{id}/translate/{lang}"));

    render_admin_template(
        state,
        &crate::routes::helpers::get_user_context(session, state).await,
        "admin/content-translate-edit.html",
        context,
    )
    .await
}

/// Save a translation for one language.
///
/// POST /admin/content/{id}/translate/{lang}
///
/// The kernel's first write path for `item_translation`. The table has been
/// read since it was added — the request overlay, the gather join, the sitemap
/// and the translated menu labels all consult it — and until now nothing but
/// SQL could put a row in it, so every one of those readers was reading
/// something no part of the product could produce.
async fn translation_save(
    State(state): State<AppState>,
    session: Session,
    Path((id, lang)): Path<(Uuid, String)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "translate content").await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };

    let Some(item) = state.items().load(id).await.ok().flatten() else {
        return render_not_found();
    };

    // The user, so the save can refuse a translated value for a field this
    // user may not edit: a translation writes field values like any other save.
    let user_ctx = super::helpers::admin_user_context(&state, &user).await;

    // An item this translator may not view is not one they may write a
    // translation onto, and the refusal is the one a missing item produces.
    if !state
        .items()
        .check_access(&item, "view", &user_ctx)
        .await
        .unwrap_or(false)
    {
        return render_not_found();
    }

    // A language the site does not know is a 404, exactly as it is on the GET:
    // the two have to agree, or the form renders at a URL that refuses to save.
    if !state.known_languages().iter().any(|l| l == &lang) {
        return render_not_found();
    }

    // Translating an item into the language it is already written in would
    // produce a row the overlay then applies on top of the original, which is
    // at best a no-op and at worst a second, diverging copy of the same text.
    if lang == item.language {
        return super::helpers::render_error(
            "This item is already written in that language. Translate it into a different one.",
        );
    }

    // The form as the kernel built it for this user, checked once the
    // permission and the item's own gates have answered, so each refusal
    // above is the one the GET gives.
    let posted = PostedForm(pairs);
    let title = posted.get("title").unwrap_or_default().trim().to_string();
    let mut errors = Vec::new();
    if title.is_empty() {
        errors.push(ValidationError::field(
            "title",
            "A translation needs a title.",
        ));
    }
    match admin_form::check(
        &state,
        &session,
        &user,
        &posted,
        TRANSLATION_FORM_ID,
        errors,
    )
    .await
    {
        Ok(()) => {}
        Err(Ok(errors)) => {
            return translation_page(&state, &session, &user, id, &lang, Some(&posted), &errors)
                .await;
        }
        Err(Err(response)) => return response,
    }

    // Same exclusion rule the content form uses: `_`-prefixed keys are form
    // machinery, `op` is the button, and `title` is carried on its own
    // column. A repeated key keeps its last value.
    let mut fields = serde_json::Map::new();
    for (key, value) in &posted.0 {
        if !key.starts_with('_') && key != "title" && key != "op" {
            fields.insert(key.clone(), serde_json::Value::String(value.clone()));
        }
    }
    let fields = serde_json::Value::Object(fields);

    // Through the service's translation write, the one `item-api` uses: it
    // decides the write again, drops the item from the cache and fires
    // `tap_item_update`, so a translation is an edit wherever it comes from.
    match state
        .items()
        .translate(id, &lang, &title, &fields, &user_ctx)
        .await
    {
        Ok(_) => {
            tracing::info!(item_id = %id, language = %lang, "translation saved");
            let msg = format!("The {lang} translation has been saved.");
            if let Err(e) = session.insert(TRANSLATION_FLASH_KEY, &msg).await {
                tracing::warn!(error = %e, "failed to set flash message");
            }
            Redirect::to(&format!("/admin/content/{id}/translate/{lang}")).into_response()
        }
        Err(e) if e.downcast_ref::<TranslationRefused>().is_some() => render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, item_id = %id, language = %lang, "failed to save translation");
            render_server_error("Failed to save the translation.")
        }
    }
}

/// Remove a translation.
///
/// POST /admin/content/{id}/translate/{lang}/delete
async fn translation_delete(
    State(state): State<AppState>,
    session: Session,
    Path((id, lang)): Path<(Uuid, String)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    let user = match require_permission(&state, &session, "translate content").await {
        Ok(user) => user,
        Err(refusal) => return refusal,
    };

    // The item is loaded for one reason: to ask the seam about it. Removing a
    // translation is a write to an item, and an item this translator may not
    // view is not theirs to write to.
    let user_ctx = super::helpers::admin_user_context(&state, &user).await;
    let Some(item) = state.items().load(id).await.ok().flatten() else {
        return render_not_found();
    };
    if !state
        .items()
        .check_access(&item, "view", &user_ctx)
        .await
        .unwrap_or(false)
    {
        return render_not_found();
    }

    // The edit page's Remove button, or the confirmation page standing in
    // for it.
    let posted = PostedForm(pairs);
    match admin_form::check(&state, &session, &user, &posted, ROW_FORM_ID, Vec::new()).await {
        Ok(()) => {}
        Err(Ok(_)) => return render_not_found(),
        Err(Err(response)) => return response,
    }

    match state
        .items()
        .withdraw_translation(id, &lang, &user_ctx)
        .await
    {
        Ok(removed) => {
            let msg = if removed {
                format!("The {lang} translation has been removed.")
            } else {
                format!("There was no {lang} translation to remove.")
            };
            tracing::info!(item_id = %id, language = %lang, removed, "translation delete");
            if let Err(e) = session.insert(TRANSLATION_FLASH_KEY, &msg).await {
                tracing::warn!(error = %e, "failed to set flash message");
            }
            Redirect::to(&format!("/admin/content/{id}/translate")).into_response()
        }
        Err(e) if e.downcast_ref::<TranslationRefused>().is_some() => render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, item_id = %id, language = %lang, "failed to delete translation");
            render_server_error("Failed to remove the translation.")
        }
    }
}
