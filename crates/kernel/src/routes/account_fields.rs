//! A signed-in member's own account fields and profile-type tabs (B292).
//!
//! `/user/profile/fields` edits the fields every account carries
//! (`content::account_field`); `/user/profile/type/{type}` edits one profile
//! type's tab, created on first save for an optional type and kept for a
//! required one. Both go through the same forms pipeline every other form
//! does (`FormService`, `tap_form_alter`/`tap_form_validate`/`tap_form_submit`),
//! built from the field bundle through `content::form::FormBuilder` exactly
//! as an item form is — there is no second way to turn a `FieldDefinition`
//! into a widget.
//!
//! Visibility (`content::profile_access`) governs who else sees a field, not
//! whether its owner may edit it here: an owner edits every field of their
//! own account and their own profiles, subject only to a plugin's
//! `tap_form_alter`/`tap_field_access` "edit" answer.

use std::collections::HashMap;

use axum::extract::{Path, State};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Form as AxumForm, Router};
use tower_sessions::Session;

use trovato_sdk::types::{ContentTypeDefinition, FieldDefinition};

use crate::content::profile_type::ProfileType;
use crate::content::submission::{PostedForm, build_item_fields, permitted_text_formats};
use crate::content::{FieldMode, FormBuilder, account_field, profile_type};
use crate::form::{FormElement, ValidationError};
use crate::models::{User, UserProfile};
use crate::state::AppState;
use crate::tap::UserContext;

use super::helpers::{render_not_found, render_server_error, require_login, user_context_for};

/// A synthetic content type wrapping a field bundle, so `FormBuilder` and
/// `build_item_fields` — both written against `ContentTypeDefinition` — work
/// for account and profile-type fields unchanged.
pub(crate) fn synthetic_content_type(
    item_type: &str,
    label: &str,
    fields: Vec<FieldDefinition>,
) -> ContentTypeDefinition {
    ContentTypeDefinition {
        machine_name: item_type.to_string(),
        label: label.to_string(),
        description: String::new(),
        title_label: None,
        fields,
    }
}

/// View/edit decisions for every field of `content_type`, for `viewer`
/// editing their own account: no visibility baseline (see module docs), the
/// plain `tap_field_access` answer only, exactly as `routes::item::field_modes_for`
/// decides an item form's.
pub(crate) async fn field_modes(
    state: &AppState,
    viewer: &UserContext,
    item_type_key: &str,
    content_type: &ContentTypeDefinition,
    creating: bool,
) -> HashMap<String, FieldMode> {
    super::item::field_modes_for(state, viewer, item_type_key, content_type, creating).await
}

/// [`FormBuilder::field_set_elements`], each top-level element's weight
/// shifted by `base_weight`, so several field bundles (the registration
/// form's built-in fields, then account fields, then each profile type shown
/// at registration) can share one form without colliding weights. A
/// container field's own children keep their relative order: only the
/// returned elements' own weights move.
pub(crate) fn weighted_field_elements(
    builder: &FormBuilder,
    stored: Option<&serde_json::Map<String, serde_json::Value>>,
    base_weight: i32,
) -> Vec<(String, FormElement)> {
    builder
        .field_set_elements(stored)
        .into_iter()
        .map(|(name, element)| {
            let weight = element.weight;
            (name, element.weight(base_weight + weight))
        })
        .collect()
}

/// The form both the account fields screen and a profile type's tab build:
/// the field widgets, through the one place `FieldType` becomes one, plus a
/// submit button. No title, no status, no revision log — this is not an item.
fn build_fields_form(
    form_id: &str,
    action: &str,
    content_type: &ContentTypeDefinition,
    modes: HashMap<String, FieldMode>,
    stored: &serde_json::Value,
    permitted_formats: Vec<String>,
) -> crate::form::Form {
    let builder = FormBuilder::new(content_type.clone())
        .with_field_modes(modes)
        .with_permitted_formats(permitted_formats);
    let mut form = crate::form::Form::new(form_id).action(action);
    for (name, element) in builder.field_set_elements(stored.as_object()) {
        form = form.element(name, element);
    }
    form.element("op", FormElement::submit("Save").weight(1000))
}

// ─── Account fields ─────────────────────────────────────────────────────────

const ACCOUNT_FORM_ID: &str = "account_fields_form";

/// GET /user/profile/fields
async fn edit_form(State(state): State<AppState>, session: Session) -> Response {
    let user = match require_login(&state, &session).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    render(&state, &session, &user, &[]).await
}

async fn render(
    state: &AppState,
    session: &Session,
    user: &User,
    errors: &[ValidationError],
) -> Response {
    let viewer = user_context_for(state, user).await;
    let fields = account_field::all();
    if fields.is_empty() {
        return Redirect::to("/user/profile").into_response();
    }
    let content_type = synthetic_content_type(account_field::ITEM_TYPE_KEY, "Account", (*fields).clone());
    let modes = field_modes(state, &viewer, account_field::ITEM_TYPE_KEY, &content_type, false).await;
    let stored = user.account_field_values();
    let form = build_fields_form(
        ACCOUNT_FORM_ID,
        "/user/profile/fields",
        &content_type,
        modes,
        &stored,
        permitted_text_formats(&viewer),
    );
    let html = match super::admin_form::render_as(state, session, &viewer, form, errors).await {
        Ok(html) => html,
        Err(refusal) => return refusal,
    };
    let mut context = tera::Context::new();
    context.insert("fields_form", &html);
    super::helpers::inject_site_context(state, session, &mut context, "/user/profile/fields").await;
    match state.theme().tera().render("user/profile-fields.html", &context) {
        Ok(html) => axum::response::Html(html).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to render the account fields form");
            render_server_error("The account fields page could not be displayed.")
        }
    }
}

/// POST /user/profile/fields
async fn edit_submit(
    State(state): State<AppState>,
    session: Session,
    AxumForm(pairs): AxumForm<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_login(&state, &session).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let viewer = user_context_for(&state, &user).await;
    let fields = account_field::all();
    let content_type = synthetic_content_type(account_field::ITEM_TYPE_KEY, "Account", (*fields).clone());
    let modes = field_modes(&state, &viewer, account_field::ITEM_TYPE_KEY, &content_type, false).await;
    let rendered: Vec<String> = content_type
        .fields
        .iter()
        .filter(|f| modes.get(&f.field_name).copied().unwrap_or_default() != FieldMode::Hidden)
        .map(|f| f.field_name.clone())
        .collect();
    let stored = user.account_field_values();
    let formats = permitted_text_formats(&viewer);
    let built = build_item_fields(
        stored.as_object(),
        &content_type,
        &rendered,
        &posted,
        &formats,
    );
    let extra = built.clone().err().unwrap_or_default();

    let form_state = match super::admin_form::check_as(
        &state,
        &session,
        &viewer,
        &posted,
        ACCOUNT_FORM_ID,
        extra,
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return render(&state, &session, &user, &errors).await,
        Err(Err(response)) => return response,
    };

    let Ok(new_values) = built else {
        // Unreachable: `check_as` only succeeds when `extra` was empty, and
        // `extra` is exactly `built`'s errors.
        return render_server_error("The account fields could not be saved.");
    };

    match crate::models::User::set_account_fields(
        state.db(),
        user.id,
        &serde_json::Value::Object(new_values),
    )
    .await
    {
        Ok(_) => {
            super::admin_form::submitted(&state, &user, &form_state, &posted).await;
            Redirect::to("/user/profile/fields").into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to save account field values");
            render_server_error("Failed to save your account fields.")
        }
    }
}

// ─── Profile type tabs ───────────────────────────────────────────────────────

fn profile_form_id(type_name: &str) -> String {
    format!("profile_type_{type_name}_form")
}

fn delete_form_id(type_name: &str) -> String {
    format!("profile_type_{type_name}_delete_form")
}

/// The profile type named `type_name`, if it exists and this account's
/// roles qualify for it.
fn applicable_type(type_name: &str, viewer: &UserContext) -> Option<ProfileType> {
    let t = profile_type::get(type_name)?;
    t.applies_to_roles(viewer.roles()).then_some(t)
}

/// GET /user/profile/type/{type}
async fn edit_profile_form(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
) -> Response {
    let user = match require_login(&state, &session).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    render_profile_type(&state, &session, &user, &type_name, &[]).await
}

async fn render_profile_type(
    state: &AppState,
    session: &Session,
    user: &User,
    type_name: &str,
    errors: &[ValidationError],
) -> Response {
    let viewer = user_context_for(state, user).await;
    let Some(t) = applicable_type(type_name, &viewer) else {
        return render_not_found();
    };
    if t.required {
        if let Err(e) = UserProfile::create_if_absent(state.db(), user.id, type_name).await {
            tracing::warn!(error = %e, type_name, "failed to attach a required profile type");
        }
    }
    let existing = UserProfile::find(state.db(), user.id, type_name)
        .await
        .unwrap_or_default();
    let stored = existing
        .as_ref()
        .map(|p| p.fields.clone())
        .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));

    let content_type = synthetic_content_type(&t.item_type_key(), &t.label, t.fields.clone());
    let modes = field_modes(
        state,
        &viewer,
        &t.item_type_key(),
        &content_type,
        existing.is_none(),
    )
    .await;
    let form = build_fields_form(
        &profile_form_id(type_name),
        &format!("/user/profile/type/{type_name}"),
        &content_type,
        modes,
        &stored,
        permitted_text_formats(&viewer),
    );
    let html = match super::admin_form::render_as(state, session, &viewer, form, errors).await {
        Ok(html) => html,
        Err(refusal) => return refusal,
    };
    let mut context = tera::Context::new();
    context.insert("fields_form", &html);
    context.insert("profile_type", &t.type_name);
    context.insert("profile_label", &t.label);
    if !t.required && existing.is_some() {
        let delete_form = crate::form::Form::new(delete_form_id(type_name))
            .action(&format!("/user/profile/type/{type_name}/delete"))
            .element(
                "op",
                FormElement::submit("Remove this profile").weight(0),
            );
        match super::admin_form::render_as(state, session, &viewer, delete_form, &[]).await {
            Ok(html) => context.insert("delete_form", &html),
            Err(refusal) => return refusal,
        }
    }
    super::helpers::inject_site_context(
        state,
        session,
        &mut context,
        &format!("/user/profile/type/{type_name}"),
    )
    .await;
    match state.theme().tera().render("user/profile-fields.html", &context) {
        Ok(html) => axum::response::Html(html).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to render a profile type form");
            render_server_error("The profile page could not be displayed.")
        }
    }
}

/// POST /user/profile/type/{type}
async fn submit_profile_form(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
    AxumForm(pairs): AxumForm<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_login(&state, &session).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let viewer = user_context_for(&state, &user).await;
    let Some(t) = applicable_type(&type_name, &viewer) else {
        return render_not_found();
    };
    let existing = UserProfile::find(state.db(), user.id, &type_name)
        .await
        .unwrap_or_default();
    let stored = existing
        .as_ref()
        .map(|p| p.fields.clone())
        .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new()));

    let content_type = synthetic_content_type(&t.item_type_key(), &t.label, t.fields.clone());
    let modes = field_modes(
        &state,
        &viewer,
        &t.item_type_key(),
        &content_type,
        existing.is_none(),
    )
    .await;
    let rendered: Vec<String> = content_type
        .fields
        .iter()
        .filter(|f| modes.get(&f.field_name).copied().unwrap_or_default() != FieldMode::Hidden)
        .map(|f| f.field_name.clone())
        .collect();
    let formats = permitted_text_formats(&viewer);
    let built = build_item_fields(
        stored.as_object(),
        &content_type,
        &rendered,
        &posted,
        &formats,
    );
    let extra = built.clone().err().unwrap_or_default();

    let form_state = match super::admin_form::check_as(
        &state,
        &session,
        &viewer,
        &posted,
        &profile_form_id(&type_name),
        extra,
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(errors)) => return render_profile_type(&state, &session, &user, &type_name, &errors).await,
        Err(Err(response)) => return response,
    };

    let Ok(new_values) = built else {
        return render_server_error("The profile could not be saved.");
    };

    match UserProfile::upsert(
        state.db(),
        user.id,
        &type_name,
        &serde_json::Value::Object(new_values),
    )
    .await
    {
        Ok(_) => {
            super::admin_form::submitted(&state, &user, &form_state, &posted).await;
            Redirect::to(&format!("/user/profile/type/{type_name}")).into_response()
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to save a user profile");
            render_server_error("Failed to save your profile.")
        }
    }
}

/// POST /user/profile/type/{type}/delete — remove an optional profile the
/// account carries. A required type cannot be removed this way.
async fn delete_profile(
    State(state): State<AppState>,
    session: Session,
    Path(type_name): Path<String>,
    AxumForm(pairs): AxumForm<Vec<(String, String)>>,
) -> Response {
    let posted = PostedForm(pairs);
    let user = match require_login(&state, &session).await {
        Ok(u) => u,
        Err(resp) => return resp,
    };
    let viewer = user_context_for(&state, &user).await;
    let Some(t) = applicable_type(&type_name, &viewer) else {
        return render_not_found();
    };
    if t.required {
        return render_not_found();
    }
    let form_state = match super::admin_form::check_as(
        &state,
        &session,
        &viewer,
        &posted,
        &delete_form_id(&type_name),
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Ok(_errors)) => return render_profile_type(&state, &session, &user, &type_name, &[]).await,
        Err(Err(response)) => return response,
    };
    if let Err(e) = UserProfile::delete(state.db(), user.id, &type_name).await {
        tracing::error!(error = %e, "failed to delete a user profile");
        return render_server_error("Failed to remove the profile.");
    }
    super::admin_form::submitted(&state, &user, &form_state, &posted).await;
    Redirect::to("/user/profile").into_response()
}

pub fn router() -> Router<AppState> {
    Router::new()
        .route("/user/profile/fields", get(edit_form).post(edit_submit))
        .route(
            "/user/profile/type/{type}",
            get(edit_profile_form).post(submit_profile_form),
        )
        .route("/user/profile/type/{type}/delete", post(delete_profile))
}
