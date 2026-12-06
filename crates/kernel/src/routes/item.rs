//! Item CRUD route handlers.
//!
//! Provides endpoints for viewing, creating, editing, and deleting content items.

use axum::{
    Extension, Form, Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Redirect, Response},
    routing::{get, post},
};
use serde::{Deserialize, Serialize};
use tower_sessions::Session;
use uuid::Uuid;

use crate::content::submission::PostedForm;
use crate::content::{
    FieldMode, FilterPipeline, ItemRevisions, RevisionAccess, RevisionDeleted, RevisionSelection,
};
use crate::error::AppError;
use crate::form::FormElement;
use crate::middleware::language::ResolvedLanguage;
use crate::models::stage::LIVE_STAGE_ID;
use crate::models::{CreateItem, UpdateItem, UrlAlias};
use crate::pagination::{Page, PageParams};
use crate::state::AppState;
use crate::tap::UserContext;

use super::helpers::html_escape;

/// The revision list's one revert form. Each row's Revert button joins it
/// through its `form` attribute and posts to its own revision's address with
/// `formaction`, so the list builds one form however long the history is.
const REVERT_FORM_ID: &str = "revision_revert_form";

/// The revision list's compare form, a GET form. The rows' From and To radio
/// buttons and the Compare button join it through their `form` attribute.
const COMPARE_FORM_ID: &str = "revision-compare";

/// The form on the page that confirms deleting one past revision.
const REVISION_DELETE_FORM_ID: &str = "revision_delete_form";

/// Response for successful item operations.
#[derive(Debug, Serialize)]
pub struct ItemResponse {
    pub id: Uuid,
    pub title: String,
    pub item_type: String,
    pub status: i16,
}

/// Full item response for JSON API.
#[derive(Debug, Serialize)]
pub struct ItemApiResponse {
    pub id: Uuid,
    #[serde(rename = "type")]
    pub item_type: String,
    pub title: String,
    pub status: i16,
    pub author_id: Uuid,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<AuthorResponse>,
    pub created: i64,
    pub changed: i64,
    pub promote: i16,
    pub sticky: i16,
    pub fields: serde_json::Value,
    pub stage_id: Uuid,
    /// Links copies of the same logical item across stages.
    pub item_group_id: Uuid,
}

/// Author information for embedding.
#[derive(Debug, Clone, Serialize)]
pub struct AuthorResponse {
    pub id: Uuid,
    pub name: String,
}

/// One item's author for `/api/item`'s `include=author`: `None` when the id
/// matches no user row at all. Resolved through `UserService::find_many`, the
/// one cached author lookup the item page and a gather row
/// (`UserService::author_views`) go through too.
async fn resolve_author(state: &AppState, author_id: Uuid) -> Option<AuthorResponse> {
    state
        .users()
        .find_many(&[author_id])
        .await
        .ok()?
        .remove(&author_id)
        .map(|user| AuthorResponse {
            id: user.id,
            name: user.shown_name().to_string(),
        })
}

/// Query parameters for listing items.
#[derive(Debug, Deserialize)]
pub struct ListItemsQuery {
    #[serde(rename = "type")]
    pub item_type: Option<String>,
    pub status: Option<i16>,
    pub author_id: Option<Uuid>,
    pub include: Option<String>,
}

/// Query parameters for an item page.
#[derive(Debug, Default, Deserialize)]
pub struct ViewItemQuery {
    /// Outcome of a comment just posted from the page's own form: `posted`,
    /// `pending` or `error`. Set by the redirect the comment route issues for a
    /// form submission, so a reader without JavaScript is told what happened —
    /// a held comment would otherwise appear to have vanished.
    pub comment: Option<String>,
    /// The page of the comment thread, from 1. Read loosely: a value that is
    /// not a number is the first page, not a 400 for the whole item page.
    pub page: Option<String>,
}

/// Query parameters for getting a single item.
#[derive(Debug, Deserialize)]
pub struct GetItemQuery {
    pub include: Option<String>,
}

/// Request for creating an item.
#[derive(Debug, Deserialize)]
pub struct CreateItemRequest {
    pub title: String,
    pub status: Option<i16>,
    pub fields: Option<serde_json::Value>,
    pub log: Option<String>,
}

/// Request for updating an item.
#[derive(Debug, Deserialize)]
pub struct UpdateItemRequest {
    pub title: Option<String>,
    pub status: Option<i16>,
    pub fields: Option<serde_json::Value>,
    pub log: Option<String>,
    pub url_alias: Option<String>,
}

// =============================================================================
// G-ITEM-FORM-MISMATCH — one submission shape for two request encodings
// =============================================================================

/// The hidden input `FormBuilder` emits beside the published checkbox.
///
/// `_`-prefixed, so it is form machinery and never stored as a field.
const STATUS_RENDERED_KEY: &str = "_status_rendered";

/// One item create/update submission, however it arrived.
///
/// `GET /item/add/{type}` renders an HTML `<form>`, and an HTML form posts
/// `application/x-www-form-urlencoded` — but the matching `POST` extracted
/// `Json<CreateItemRequest>`, so **submitting the page the kernel had just
/// rendered was a 415 by construction** (`G-ITEM-FORM-MISMATCH`, Argus M3). The
/// edit pair had the same defect, and its URL-alias input was concatenated
/// *after* `</form>`, so it was never submitted either.
///
/// Rather than delete the form or break the JSON API, the route now accepts
/// both encodings and normalizes them here. JSON requests are byte-for-byte
/// unchanged, including where their CSRF token comes from:
///
/// - `application/json` → the existing request body; CSRF from the
///   `X-CSRF-Token` header.
/// - `application/x-www-form-urlencoded` → the forms pipeline: CSRF from the
///   `_token` hidden input, because an HTML form cannot set a header, checked
///   by `FormService::process` with the form state.
///
/// A form body's field values are not read here: they go to
/// [`crate::content::submission::build_item_fields`] with the form state's
/// rendered list, so a save writes what the form showed and nothing else.
#[derive(Debug, Default)]
pub struct ItemSubmission {
    /// New title. `None` on an update means "leave it".
    pub title: Option<String>,
    /// Published flag.
    pub status: Option<i16>,
    /// Dynamic content fields, from a JSON body. A form body leaves this
    /// `None` and carries [`Self::posted`] instead.
    pub fields: Option<serde_json::Value>,
    /// Every pair of a form body, for the forms pipeline; `None` on JSON.
    pub posted: Option<crate::content::submission::PostedForm>,
    /// Revision log message.
    pub log: Option<String>,
    /// URL alias, update path only.
    pub url_alias: Option<String>,
    /// The stage asked for, as sent: `_stage` on a form, `stage_id` in JSON.
    /// Read through `ItemSubmission::requested_stage`.
    pub stage: Option<String>,
    /// The content moderation state asked for, on a moderated type:
    /// `moderation_state` on a form and in JSON.
    pub moderation_state: Option<String>,
    /// The item's own comment override asked for (B239): `inherit`, `open`,
    /// `closed` or `hidden`, `comment_override` on a form and `comment_mode`
    /// in JSON. `None` leaves it; `ItemService::set_comment_mode` normalizes
    /// the rest.
    pub comment_mode: Option<String>,
    /// The retention window asked for (B385b), as sent: `retention_days` on a
    /// form and in JSON (a number, or `null` for none). `None` when it was not
    /// sent, which leaves it. Read through `ItemSubmission::retention`.
    pub retention_days: Option<String>,
}

impl ItemSubmission {
    /// The retention window this submission asks for: the outer `None` when
    /// it said nothing, `Some(None)` for none, `Some(Some(days))` for a
    /// window. A value that is not a window is a 400. Whether this user may
    /// set it is `ItemService`'s decision.
    fn retention(&self) -> Result<Option<Option<i32>>, AppError> {
        match self.retention_days.as_deref() {
            None => Ok(None),
            Some(value) => super::item_form::parse_retention_days(value)
                .map(Some)
                .map_err(AppError::bad_request),
        }
    }

    /// The stage this submission asks for: `None` when it asked for none (or
    /// sent an empty value, the selector's "stay"), a 400 when the value is not
    /// a stage id. Whether the item may go there is `ItemService`'s decision.
    fn requested_stage(&self) -> Result<Option<Uuid>, AppError> {
        match self.stage.as_deref().map(str::trim) {
            None | Some("") => Ok(None),
            Some(value) => Uuid::parse_str(value)
                .map(Some)
                .map_err(|_| AppError::bad_request("stage must be a stage id")),
        }
    }

    /// Build a submission from a decoded urlencoded form body.
    fn from_form(pairs: Vec<(String, String)>) -> Self {
        let form = crate::content::submission::PostedForm(pairs);
        let get = |name: &str| form.get(name).map(str::to_string);

        Self {
            title: get("title"),
            // A checkbox posts nothing when unchecked, so an absent `status`
            // means "unpublished" — but only if the control was on the page at
            // all. The form renders it only for a user who may publish, and
            // stamps `_status_rendered` beside it; without that marker the
            // submission says nothing about status rather than silently
            // unpublishing the item.
            status: form
                .contains(STATUS_RENDERED_KEY)
                .then(|| i16::from(form.contains("status"))),
            fields: None,
            log: get("log")
                .map(|l| l.trim().to_string())
                .filter(|l| !l.is_empty()),
            url_alias: get("url_alias"),
            stage: get("_stage"),
            moderation_state: get("moderation_state").filter(|s| !s.is_empty()),
            comment_mode: super::item_form::requested_comment_mode(&form),
            retention_days: form
                .contains(super::item_form::RETENTION_RENDERED)
                .then(|| get(super::item_form::RETENTION_FIELD).unwrap_or_default()),
            posted: Some(form),
        }
    }

    /// Build a submission from a decoded JSON body.
    fn from_json(body: serde_json::Value) -> Self {
        Self {
            title: body.get("title").and_then(|v| v.as_str()).map(String::from),
            status: body
                .get("status")
                .and_then(serde_json::Value::as_i64)
                .map(|n| n as i16),
            fields: body.get("fields").cloned(),
            log: body.get("log").and_then(|v| v.as_str()).map(String::from),
            url_alias: body
                .get("url_alias")
                .and_then(|v| v.as_str())
                .map(String::from),
            stage: body
                .get("stage_id")
                .and_then(|v| v.as_str())
                .map(String::from),
            moderation_state: body
                .get("moderation_state")
                .and_then(|v| v.as_str())
                .map(String::from),
            comment_mode: body
                .get("comment_mode")
                .and_then(|v| v.as_str())
                .map(String::from),
            retention_days: body.get("retention_days").map(|v| match v {
                serde_json::Value::Null => String::new(),
                serde_json::Value::String(s) => s.clone(),
                other => other.to_string(),
            }),
            posted: None,
        }
    }
}

impl<S: Send + Sync> axum::extract::FromRequest<S> for ItemSubmission {
    type Rejection = AppError;

    async fn from_request(req: axum::extract::Request, state: &S) -> Result<Self, Self::Rejection> {
        let content_type = req
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();

        if content_type.starts_with("application/x-www-form-urlencoded") {
            let Form(form) = Form::<Vec<(String, String)>>::from_request(req, state)
                .await
                .map_err(|e| AppError::bad_request(format!("invalid form body: {e}")))?;
            return Ok(Self::from_form(form));
        }

        // Everything else keeps the pre-existing JSON behaviour, including the
        // 415 an unsupported content type already produced.
        let Json(body) = Json::<serde_json::Value>::from_request(req, state)
            .await
            .map_err(|e| AppError::bad_request(format!("invalid JSON body: {e}")))?;
        Ok(Self::from_json(body))
    }
}

/// Map a service error to its response, turning a write the gates refused into
/// a 403 that names what was refused.
///
/// `WriteDenied` is the typed error both item write gates return
/// (`ItemService::gate_field_writes` and `ItemService::gate_publish`); the
/// field names it carries are already public through `/api/content-types`, so
/// naming them is what lets a client fix its request. Everything else keeps the
/// behaviour it had: the item-level `access denied` bail is a 403, and an
/// unrecognized error is a 500 with `context`.
fn write_error(e: anyhow::Error, context: &'static str) -> AppError {
    if let Some(denied) = e.downcast_ref::<crate::content::WriteDenied>() {
        return AppError::forbidden(denied.to_string());
    }
    if let Some(invalid) = e.downcast_ref::<crate::content::PageBuilderInvalid>() {
        return page_builder_invalid(invalid);
    }
    // A value the field value check refused (cardinality, a tag outside the
    // field's category) is the client's to fix: 422, naming each one.
    if let Some(invalid) = e.downcast_ref::<crate::content::InvalidFieldValues>() {
        return AppError::validation(
            invalid
                .0
                .iter()
                .map(|v| AppError::field_error(v.field.clone(), "invalid_value", v.message.clone()))
                .collect(),
        );
    }
    if let Some(refused) = e.downcast_ref::<crate::content::owned_vocabulary::TermsNotOwned>() {
        return AppError::validation(
            refused
                .0
                .iter()
                .map(|(field, message)| {
                    AppError::field_error(field.clone(), "invalid", message.clone())
                })
                .collect(),
        );
    }
    if e.to_string().contains("access denied") {
        return AppError::forbidden("Access denied");
    }
    AppError::internal_ctx(e, context)
}

/// A 422 naming every value a page builder field refused, each at
/// `<item field>.<place in the page>.<component field>`, e.g.
/// `field_layout.content[2].cards[1].title`.
pub(crate) fn page_builder_invalid(invalid: &crate::content::PageBuilderInvalid) -> AppError {
    AppError::validation(
        invalid
            .0
            .iter()
            .map(|(field, error)| {
                let mut path = field.clone();
                for part in [&error.location, &error.field] {
                    if !part.is_empty() {
                        path.push('.');
                        path.push_str(part);
                    }
                }
                let message = if error.component.is_empty() {
                    error.message.clone()
                } else {
                    format!("{}: {}", error.component, error.message)
                };
                AppError::field_error(path, "invalid", message)
            })
            .collect(),
    )
}

/// Create the item router.
pub fn router() -> Router<AppState> {
    Router::new()
        // View item
        .route("/item/{id}", get(view_item))
        // Add item form and submission
        .route("/item/add/{type}", get(add_item_form))
        .route("/item/add/{type}", post(create_item))
        // Edit item form and submission
        .route("/item/{id}/edit", get(edit_item_form))
        .route("/item/{id}/edit", post(update_item))
        // Delete item: a confirmation page, then the POST it sends
        .route("/item/{id}/delete", get(delete_item_page).post(delete_item))
        // Revision history
        .route("/item/{id}/revisions", get(list_revisions))
        .route("/item/{id}/revisions/compare", get(compare_revisions))
        .route("/item/{id}/latest", get(latest_version))
        .route("/item/{id}/revisions/{rev_id}", get(preview_revision))
        .route("/item/{id}/revert/{rev_id}", post(revert_revision))
        .route(
            "/item/{id}/revisions/{rev_id}/delete",
            get(confirm_delete_revision).post(delete_revision),
        )
}

/// The item JSON API, under `/api/v1` ([`super::api`]).
pub fn api() -> super::api::ApiRoutes {
    use super::api::doc;
    super::api::ApiRoutes::new("content")
        .get(
            "/content-types",
            list_content_types,
            doc("List content type machine names")
                .paged(100, 100)
                .alias(),
        )
        .get(
            "/items",
            list_items_api,
            doc("List content items with filters and pagination")
                .query("type", "Content type filter")
                .query("status", "Status filter: 1 published, 0 unpublished")
                .query("author_id", "Author UUID filter")
                .query("include", "`author` to embed each item's author")
                .paged(20, 100)
                .alias(),
        )
        .get(
            "/items/{type}",
            list_items_by_type,
            doc("List the items of one content type")
                .paged(20, 100)
                .alias(),
        )
        .get(
            "/item/{id}",
            get_item_api,
            doc("Get a single content item by ID")
                .query("include", "`author` to embed the item's author")
                .alias(),
        )
}

// The session-derived loader lives in `routes::helpers` alongside its sibling
// for handlers that already hold a `User`, so there is one implementation of
// "the viewer's real permissions" rather than one per module. Re-exported here
// because the read-path routes (comments, gather, search, file, batch, api_v1)
// reach it as `routes::item::get_user_context`.
pub(crate) use super::helpers::get_user_context;

/// Determine which text formats the user is allowed to use.
///
/// Admins get all formats. Other users get formats based on their
/// `"use filtered_html"` and `"use full_html"` permissions.
/// `plain_text` is always allowed (handled by FormBuilder).
/// The render mode for every field of `content_type`, for this viewer.
///
/// Two batched field-access decisions — `"view"` and `"edit"` — one dispatch
/// each, and [`FieldMode::from_decisions`] turns the pair into a mode. The edit
/// form used to render every field of the type with its stored value, which
/// showed a viewer the contents of fields the read paths were careful to drop.
pub(crate) async fn field_modes_for(
    state: &AppState,
    user: &UserContext,
    item_type: &str,
    content_type: &trovato_sdk::types::ContentTypeDefinition,
    creating: bool,
) -> std::collections::HashMap<String, FieldMode> {
    let names: Vec<String> = content_type
        .fields
        .iter()
        .map(|f| f.field_name.clone())
        .collect();
    let may_view = state
        .items()
        .field_access_decisions(user, item_type, &names, "view")
        .await;
    let may_edit = state
        .items()
        .field_access_decisions(user, item_type, &names, "edit")
        .await;
    names
        .into_iter()
        .map(|name| {
            let mode = FieldMode::from_decisions(
                may_view.get(&name).copied().unwrap_or(true),
                may_edit.get(&name).copied().unwrap_or(true),
                creating,
            );
            (name, mode)
        })
        .collect()
}

/// View an item.
async fn view_item(
    State(state): State<AppState>,
    Extension(lang): Extension<ResolvedLanguage>,
    requested: Option<Extension<crate::middleware::RequestedPath>>,
    session: Session,
    Path(id): Path<Uuid>,
    Query(query): Query<ViewItemQuery>,
) -> Result<Html<String>, AppError> {
    let user = get_user_context(&session, &state).await;
    // The session's stage, for a holder of `use stages`: its pending
    // revision of the item is what the page shows (B441).
    let stage = super::helpers::viewer_stage(&state, &user, &session).await;

    // Load item with view tap invocation
    let (mut item, render_outputs) = match state.items().load_for_view_in(id, &user, stage).await {
        Ok(Some(data)) => data,
        Ok(None) => {
            return Err(AppError::with_status(
                StatusCode::NOT_FOUND,
                "Item not found",
            ));
        }
        Err(e) => {
            tracing::error!(error = %e, "failed to load item");
            return Err(AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal server error",
            ));
        }
    };

    // Overlay translation if the active language differs from the default
    let active_language = lang.0;
    if active_language != state.default_language() {
        super::helpers::apply_translation_overlay(state.items(), &mut item, &active_language).await;

        // The overlay may re-materialize a field `load_for_view` dropped (a
        // translation can carry a restricted field's value). Re-apply the
        // field-access filter so the SSR output never leaks it (FR-8 Story 3.6).
        let names: Vec<String> = item
            .fields
            .as_object()
            .map(|o| o.keys().cloned().collect())
            .unwrap_or_default();
        if !names.is_empty() {
            let allowed: std::collections::HashSet<String> = state
                .items()
                .accessible_fields(&user, &item.item_type, &names, "view")
                .await
                .into_iter()
                .collect();
            if let Some(obj) = item.fields.as_object_mut() {
                obj.retain(|k, _| allowed.contains(k));
            }
        }
    }

    // Look up content type field definitions for Blocks detection
    let content_type_fields = state
        .content_types()
        .get(&item.item_type)
        .map(|ct| ct.fields.clone())
        .unwrap_or_default();

    // Resolve the File and RecordReference fields once: the referenced items
    // this viewer may view, and every file of the page and of those items the
    // viewer may fetch, under the rule `/files/{path}` applies, in a fixed
    // number of statements. The rendered fields, `referenced_files` and
    // `referenced_items` all read it.
    let page = resolve_page(&state, &user, &item.fields, &content_type_fields).await;

    // Render fields through filter pipeline
    let (mut children_html, page_stylesheets, page_root) = render_item_fields(
        &state,
        &user,
        &item.fields,
        &content_type_fields,
        &active_language,
        &item.title,
        Some(&page),
    )
    .await;

    // Every plugin's `tap_item_view` output, collected once. It reaches the
    // template on its own as `plugin_output`, for a theme that lays out its own
    // fields, and is still appended to `children` exactly as before.
    // A render tree (`#type`) is drawn by the theme, not shown as JSON.
    let plugin_output: String = render_outputs
        .iter()
        .map(|output| state.theme().render_plugin_output(output))
        .collect();
    children_html.push_str(&plugin_output);

    // The File field values as the template reads them, keyed by field name,
    // from the files resolved above.
    let referenced_files = files_by_field(&item.fields, &content_type_fields, &page.files);

    // Resolve CategoryReference fields to their tags: one query for the tags,
    // one recursive query for their ancestors, and the URL of the gather route
    // that lists each tag's category. A tag of a category the viewer may not
    // read (an owned one, B189) is left out: the rule every category read
    // applies, decided once per category the fields name.
    let mut readable_categories = std::collections::HashSet::new();
    for field in &content_type_fields {
        if let trovato_sdk::types::FieldType::CategoryReference(category) = &field.field_type
            && !readable_categories.contains(category)
            && crate::content::owned_vocabulary::visible_category(&state, &user, category)
                .await
                .ok()
                .flatten()
                .is_some()
        {
            readable_categories.insert(category.clone());
        }
    }
    let gather = state.gather();
    let referenced_tags = state
        .items()
        .referenced_tags(
            &item,
            &content_type_fields,
            |category| readable_categories.contains(category),
            |category, slug| gather.tag_url(category, slug),
        )
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(error = %e, item_id = %item.id, "failed to resolve tag fields");
            std::collections::HashMap::new()
        });

    // Resolve reverse references: items that reference this item (P11g / D-57).
    //
    // For each content type's RecordReference field, a GIN-indexed JSONB
    // containment query (`fields @> '{"field": "<uuid>"}'` / `@> '{"field":
    // ["<uuid>"]}'`) returns *every* referring item of that type — superset-
    // correct, replacing the former `LIMIT 50`-per-type scan that silently
    // dropped referrers past the fiftieth. Results stay grouped by the declaring
    // content type, matching the prior output shape.
    let mut reverse_references: std::collections::HashMap<String, Vec<serde_json::Value>> =
        std::collections::HashMap::new();
    for ct in state.content_types().list_all().await {
        for field_def in &ct.fields {
            if !matches!(
                field_def.field_type,
                trovato_sdk::types::FieldType::RecordReference(_)
            ) {
                continue;
            }
            if let Ok(found) = state
                .items()
                .find_referencing(Some(&ct.machine_name), &field_def.field_name, item.id)
                .await
            {
                // Every referrer, through the shared seam: a draft pointing at
                // a published item used to name itself on that item's page.
                // `found.len()` as the page size keeps the superset-correct
                // shape — the filter is an access decision, not a cap.
                let page_size = found.len();
                let found = state
                    .items()
                    .filter_page_for_view(found, &user, "view", page_size)
                    .await;
                for found_item in found {
                    reverse_references
                        .entry(ct.machine_name.clone())
                        .or_default()
                        .push(serde_json::json!({
                            "id": found_item.id,
                            "title": found_item.title,
                            "type": found_item.item_type,
                        }));
                }
            }
        }
    }

    // Resolve item template via theme engine
    let suggestions = [
        format!("elements/item--{}--{}", item.item_type, item.id),
        format!("elements/item--{}", item.item_type),
        "elements/item".to_string(),
    ];
    let suggestion_refs: Vec<&str> = suggestions.iter().map(|s| s.as_str()).collect();
    let template = state
        .theme()
        .resolve_template(&suggestion_refs)
        .unwrap_or_else(|| "elements/item.html".to_string());

    // Build safe_urls map: only http/https URLs from item fields, keyed by field name.
    // Prevents javascript: URI injection in template href attributes where Tera
    // autoescape does not protect (it escapes HTML entities, not URI schemes).
    let mut safe_urls: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    if let Some(fields) = item.fields.as_object() {
        for (key, val) in fields {
            if let Some(url) = val.as_str()
                && (url.starts_with("http://") || url.starts_with("https://"))
            {
                safe_urls.insert(key.clone(), url.to_string());
            }
        }
    }

    let mut context = tera::Context::new();
    context.insert("item", &item);
    context.insert("children", &children_html);
    context.insert("page_stylesheets", &page_stylesheets);
    // The page's root values (declared defaults when it has no page builder
    // content), for the item and page templates and every tile on the page.
    context.insert(
        "page_root",
        &page_root.unwrap_or_else(|| {
            crate::content::page_builder::page_root_defaults(state.theme().components())
        }),
    );
    context.insert("plugin_output", &plugin_output);
    // The viewer this route already loaded, so the item template can name it
    // and `inject_site_context_for` below does not load it again.
    context.insert("viewer", &crate::theme::Viewer::of(&user));
    // The author's display name, and a profile link only when this viewer may
    // see one — so a theme prints "by {{ author.name }}" without hardcoding
    // it. A single id costs no query beyond the cached lookup `/api/item`
    // already pays for (`UserService::author_views`).
    if let Some(author) = state
        .users()
        .author_views(&[item.author_id], &user)
        .await
        .remove(&item.author_id)
    {
        context.insert("author", &author);
    }
    context.insert("referenced_items", &page.references);
    context.insert("referenced_files", &referenced_files);
    context.insert("referenced_tags", &referenced_tags);
    context.insert("reverse_references", &reverse_references);
    context.insert("safe_urls", &safe_urls);
    context.insert("active_language", &active_language);
    // The view counter (B160): this view is counted when the site counts
    // views, and the total shown to a role holding `view post access counter`.
    match state.items().record_view(item.id).await {
        Ok(Some(total)) if user.can(crate::content::view_counter::VIEW_COUNT_PERMISSION) => {
            context.insert("view_count", &total);
        }
        Ok(_) => {}
        Err(e) => tracing::warn!(error = %e, item = %item.id, "failed to count an item view"),
    }
    context.insert(
        "text_direction",
        crate::middleware::language::text_direction_for_language(&active_language),
    );

    let item_html = state
        .theme()
        .tera()
        .render(&template, &context)
        .unwrap_or_else(|_| {
            // Fallback if template rendering fails
            format!("<h1>{}</h1>{}", html_escape(&item.title), children_html)
        });

    // Wrap in page layout with site context.
    //
    // `requested_path` goes in first: this route is the common case for reaching
    // a page through an alias, so `current_path` here is `/item/{uuid}` and the
    // address the visitor typed is the only thing a menu can be matched against.
    let item_path = format!("/item/{id}");
    if let Some(Extension(crate::middleware::RequestedPath(ref requested_path))) = requested {
        context.insert("requested_path", requested_path);
    }

    // The canonical address, and every language this item can be read in with
    // its address there, computed before `inject_site_context_for` so that the
    // tiles it renders (a language switcher among them) see the same facts a
    // crawler is told below rather than none at all. Served as the front page,
    // the item's address is `/`: the canonical link and the language
    // alternates name the front page, not the path it is configured as.
    let canonical_path = if super::front::is_front_page_request() {
        "/".to_string()
    } else {
        UrlAlias::get_canonical_alias_with_context(
            state.db(),
            &item_path,
            item.stage_id,
            &active_language,
        )
        .await
        .ok()
        .flatten()
        .unwrap_or_else(|| item_path.clone())
    };
    // A theme builds a language switcher out of `available_translations`;
    // `hreflang_links` is the same facts for a crawler, and is left out
    // entirely when there is only one language to name, since a lone
    // self-referential alternate says nothing.
    let translations = super::helpers::available_translations(&state, id, &canonical_path).await;
    if translations.len() > 1 {
        context.insert(
            "hreflang_links",
            &super::helpers::build_hreflang_links(&translations, &state.default_language()),
        );
    }
    context.insert("available_translations", &translations);

    super::helpers::inject_site_context_for(&state, &session, &user, &mut context, &item_path)
        .await;

    // The breadcrumb trail, walked from the address the item was asked at, or
    // from its canonical address when that was `/item/{uuid}` (so the item
    // still gets the trail its alias gives it); none on the front page.
    //
    // Parents are looked up on the stages the request itself is served from
    // (`middleware::path_alias`): the session's stage for a holder of `use
    // stages`, then Live. A stage that does not exist has no aliases, so it
    // needs no query to rule out.
    let trail_path = requested
        .as_ref()
        .map(|Extension(crate::middleware::RequestedPath(path))| {
            super::helpers::page_path(&state, path)
        })
        .filter(|path| !path.starts_with("/item/"))
        .unwrap_or_else(|| canonical_path.clone());
    let stage_ids = match super::helpers::session_stage(&session).await {
        Some(stage) if stage != LIVE_STAGE_ID && user.can(crate::content::USE_STAGES) => {
            vec![stage, LIVE_STAGE_ID]
        }
        _ => vec![LIVE_STAGE_ID],
    };
    let breadcrumbs = super::helpers::breadcrumb_trail(
        &state,
        &user,
        &trail_path,
        &item.title,
        &stage_ids,
        &active_language,
    )
    .await;
    if !breadcrumbs.is_empty() {
        context.insert("breadcrumbs", &breadcrumbs);
    }

    // Head metadata: meta description, canonical link, Open Graph tags. Built
    // here rather than in a plugin because `<head>` is not reachable from one —
    // `tap_item_view` output is appended to the item's body. The canonical URL
    // is the item's alias when it has one, so the address a crawler indexes is
    // the address the site links to.
    let site_name = context
        .get("site_name")
        .and_then(|v| v.as_str())
        .unwrap_or("Trovato")
        .to_string();
    let page_meta = crate::content::PageMeta::for_item(
        &item,
        &canonical_path,
        &state.base_url(),
        &site_name,
        &content_type_fields,
    );
    context.insert("page_meta", &page_meta);

    // The AI Assistant's launcher, for every scope that names this item's type.
    //
    // The kernel adds it rather than the plugin, because a plugin's `tap_item_view`
    // output is appended to the body and a plugin cannot know whether the viewer
    // may open the conversation. The partial renders nothing when the assistant
    // is off; `inject_site_context` above already put that flag in the context.
    let launchers = render_item_launchers(&state, &context, &item.item_type, id);
    let item_html = format!("{launchers}{item_html}");

    // The comment thread, under the item. Empty when comments are disabled.
    let comments_html = super::comment::render_thread(
        &state,
        &session,
        &item,
        &user,
        &canonical_path,
        query.comment.as_deref(),
        query.page.as_deref().and_then(|p| p.trim().parse().ok()),
    )
    .await;
    let item_html = format!("{item_html}{comments_html}");

    let page_html = state
        .theme()
        .render_page(&item_path, &item.title, &item_html, &mut context)
        .map_err(|e| AppError::internal_ctx(e, "render item page"))?;

    Ok(Html(page_html))
}

/// Render an item's fields as its page shows them: Blocks, page builder,
/// compound sections, formatted text and plain values, each through the
/// filter pipeline.
///
/// One body for the item page and the revision preview, so a past revision is
/// shown exactly as it would have been. The caller hands in fields already cut
/// to what the viewer may see. Returns the HTML, the stylesheets the page
/// builder components in it declared, for the page head, and the first page
/// builder field's root values (`page_root`, see
/// `content::page_builder::page_root_values`), `None` when the item has no
/// page builder content. `language` is the language the page is rendered
/// in: a Link to an item is shown at that language's alias when the target
/// has one. `title` is the item's title, an image's alt text when its file
/// record has none. `page` is what the File and RecordReference fields
/// point at that `viewer` may see ([`resolve_page`]), when the caller has
/// already resolved it; `None` resolves it here, and only when such a field
/// has a value.
pub(crate) async fn render_item_fields(
    state: &AppState,
    viewer: &UserContext,
    fields: &serde_json::Value,
    content_type_fields: &[trovato_sdk::types::FieldDefinition],
    language: &str,
    title: &str,
    page: Option<&PageResolution>,
) -> (String, Vec<String>, Option<serde_json::Value>) {
    let mut children_html = String::new();
    let mut stylesheets: Vec<String> = Vec::new();
    let mut page_root: Option<serde_json::Value> = None;

    // Every file a File field in `fields` names and every item a
    // RecordReference field names, with the ones this viewer may not see
    // already left out, so a page with several is a fixed number of lookups,
    // not one per value.
    let resolved;
    let page = match page {
        Some(page) => page,
        None => {
            resolved = resolve_page(state, viewer, fields, content_type_fields).await;
            &resolved
        }
    };
    let files = &page.files;

    // Every `/item/<uuid>` a Link field in `fields` names, resolved to its
    // Live alias in one query, so a page with several links is not one round
    // trip per link.
    let link_sources: Vec<String> = fields
        .as_object()
        .map(|fields| {
            content_type_fields
                .iter()
                .filter(|f| matches!(f.field_type, trovato_sdk::types::FieldType::Link))
                .filter_map(|f| fields.get(&f.field_name))
                .flat_map(|v| crate::content::field_value::form_values(Some(v)))
                .filter_map(|v| v.get("uri").and_then(|u| u.as_str()))
                .filter(|uri| uri.starts_with("/item/"))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let link_aliases = if link_sources.is_empty() {
        std::collections::HashMap::new()
    } else {
        UrlAlias::canonical_aliases_for(
            state.db(),
            &link_sources,
            crate::models::stage::LIVE_STAGE_ID,
            language,
        )
        .await
        .unwrap_or_default()
    };

    if let Some(fields) = fields.as_object() {
        for (name, value) in fields {
            // A text field's format, stored beside it as `<name>_format`, is
            // part of that field and not a field of its own (B63).
            if is_text_format_key(content_type_fields, name) {
                continue;
            }

            if let Some(field_def) = content_type_fields.iter().find(|f| f.field_name == *name) {
                match &field_def.field_type {
                    trovato_sdk::types::FieldType::Link => {
                        let label = crate::content::revision_compare::field_label(
                            content_type_fields,
                            name,
                        );
                        let links: Vec<String> =
                            crate::content::field_value::form_values(Some(value))
                                .into_iter()
                                .filter_map(|v| render_link_value(v, &link_aliases))
                                .collect();
                        if !links.is_empty() {
                            children_html.push_str(&format!(
                                "<div class=\"field field-{}\"><strong class=\"field__label\">{}:</strong> {}</div>",
                                html_escape(name),
                                html_escape(&label),
                                links.join(", ")
                            ));
                        }
                        continue;
                    }
                    trovato_sdk::types::FieldType::List => {
                        let label = crate::content::revision_compare::field_label(
                            content_type_fields,
                            name,
                        );
                        let text = crate::content::field_value::form_values(Some(value))
                            .into_iter()
                            .filter_map(|v| v.as_str())
                            .map(|key| {
                                crate::content::field_value::list_label_for(field_def, key)
                                    .unwrap_or(key)
                            })
                            .collect::<Vec<_>>()
                            .join(", ");
                        if !text.is_empty() {
                            let filtered = FilterPipeline::for_format("plain_text").process(&text);
                            children_html.push_str(&format!(
                                "<div class=\"field field-{}\"><strong class=\"field__label\">{}:</strong> {}</div>",
                                html_escape(name),
                                html_escape(&label),
                                filtered
                            ));
                        }
                        continue;
                    }
                    trovato_sdk::types::FieldType::File => {
                        let rendered =
                            render_file_field(name, content_type_fields, value, files, title);
                        children_html.push_str(&rendered);
                        continue;
                    }
                    trovato_sdk::types::FieldType::RecordReference(_) => {
                        children_html.push_str(&render_reference_field(
                            state,
                            field_def,
                            content_type_fields,
                            &page.references,
                        ));
                        continue;
                    }
                    trovato_sdk::types::FieldType::Telephone => {
                        let label = crate::content::revision_compare::field_label(
                            content_type_fields,
                            name,
                        );
                        let links: Vec<String> =
                            crate::content::field_value::form_values(Some(value))
                                .into_iter()
                                .filter_map(render_telephone_value)
                                .collect();
                        if !links.is_empty() {
                            children_html.push_str(&format!(
                                "<div class=\"field field-{}\"><strong class=\"field__label\">{}:</strong> {}</div>",
                                html_escape(name),
                                html_escape(&label),
                                links.join(", ")
                            ));
                        }
                        continue;
                    }
                    _ => {}
                }
            }

            // Blocks field: flat JSON array of {type, weight, data}
            let is_blocks_field = content_type_fields.iter().any(|f| {
                f.field_name == *name
                    && matches!(f.field_type, trovato_sdk::types::FieldType::Blocks)
            });
            if is_blocks_field {
                if let Some(blocks) = value.as_array() {
                    let rendered = crate::content::render_blocks(blocks);
                    children_html.push_str(&format!(
                        "<div class=\"field field--blocks field-{}\">{}</div>",
                        html_escape(name),
                        rendered
                    ));
                }
                continue;
            }

            // PageBuilder field: Puck JSON component tree.
            // Detect via field type definition OR structural check (root+content keys).
            let is_page_builder_field = content_type_fields.iter().any(|f| {
                f.field_name == *name
                    && matches!(f.field_type, trovato_sdk::types::FieldType::PageBuilder)
            }) || (value.get("root").is_some()
                && value.get("content").is_some());
            if is_page_builder_field {
                match super::helpers::render_page_builder_field(state, viewer, value).await {
                    Ok(rendered) => {
                        children_html.push_str(&format!(
                            "<div class=\"field field--page-builder field-{}\">{}</div>",
                            html_escape(name),
                            rendered.html
                        ));
                        for sheet in rendered.stylesheets {
                            if !stylesheets.contains(&sheet) {
                                stylesheets.push(sheet);
                            }
                        }
                        if page_root.is_none() {
                            page_root = Some(serde_json::Value::Object(rendered.root));
                        }
                    }
                    Err(e) => {
                        tracing::warn!(field = %name, error = %e, "failed to render page builder field");
                    }
                }
                continue;
            }

            // Compound field: has "sections" array
            if let Some(sections_raw) = value.get("sections").and_then(|s| s.as_array()) {
                // Sort sections by weight for correct display order
                let mut sorted_sections = sections_raw.clone();
                sorted_sections
                    .sort_by_key(|s| s.get("weight").and_then(|w| w.as_i64()).unwrap_or(0));

                for section in &sorted_sections {
                    let section_type = section
                        .get("type")
                        .and_then(|t| t.as_str())
                        .unwrap_or("unknown");

                    // Sanitize section_type for template suggestion: only allow
                    // alphanumeric, hyphens, and underscores to prevent path traversal
                    let safe_type: String = section_type
                        .chars()
                        .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_')
                        .collect();

                    // Process section data fields through FilterPipeline
                    let mut section_fields_html = String::new();
                    if let Some(data) = section.get("data").and_then(|d| d.as_object()) {
                        for (_key, val) in data {
                            if let (Some(text), Some(fmt)) = (
                                val.get("value").and_then(|v| v.as_str()),
                                val.get("format").and_then(|v| v.as_str()),
                            ) {
                                let filtered = FilterPipeline::for_format(fmt).process(text);
                                section_fields_html.push_str(&filtered);
                            } else if let Some(text) = val.as_str() {
                                let filtered =
                                    FilterPipeline::for_format("plain_text").process(text);
                                section_fields_html.push_str(&filtered);
                            } else {
                                // Render non-string values (Integer, Float, Boolean) as
                                // escaped text so they're not silently dropped
                                if !val.is_object() && !val.is_array() && !val.is_null() {
                                    let text = val.to_string();
                                    let filtered =
                                        FilterPipeline::for_format("plain_text").process(&text);
                                    section_fields_html.push_str(&filtered);
                                }
                            }
                        }
                    }

                    // Try to resolve section template using sanitized type
                    let suggestions = [
                        format!("elements/compound-section--{safe_type}"),
                        "elements/compound-section".to_string(),
                    ];
                    let suggestion_refs: Vec<&str> =
                        suggestions.iter().map(|s| s.as_str()).collect();
                    let template = state
                        .theme()
                        .resolve_template(&suggestion_refs)
                        .unwrap_or_else(|| "elements/compound-section.html".to_string());

                    // Build sanitized section data: HTML-escape all string values
                    // so custom templates can safely use {{ section_data.field }}
                    let sanitized_data = if let Some(data) =
                        section.get("data").and_then(|d| d.as_object())
                    {
                        let mut clean = serde_json::Map::new();
                        for (k, v) in data {
                            if let Some(s) = v.as_str() {
                                clean.insert(k.clone(), serde_json::json!(html_escape(s)));
                            } else if let Some(obj) = v.as_object() {
                                // Escape string values inside nested objects like {value, format}
                                let mut inner = serde_json::Map::new();
                                for (ik, iv) in obj {
                                    if let Some(s) = iv.as_str() {
                                        inner.insert(ik.clone(), serde_json::json!(html_escape(s)));
                                    } else {
                                        inner.insert(ik.clone(), iv.clone());
                                    }
                                }
                                clean.insert(k.clone(), serde_json::Value::Object(inner));
                            } else {
                                clean.insert(k.clone(), v.clone());
                            }
                        }
                        serde_json::Value::Object(clean)
                    } else {
                        serde_json::json!({})
                    };

                    let mut section_ctx = tera::Context::new();
                    section_ctx.insert("section_data", &sanitized_data);
                    section_ctx.insert("section_type", &safe_type);
                    section_ctx.insert("section_body", &section_fields_html);

                    let section_html = state
                        .theme()
                        .tera()
                        .render(&template, &section_ctx)
                        .unwrap_or_else(|_| {
                            format!(
                                "<div class=\"compound-section compound-section--{}\">{}</div>",
                                html_escape(&safe_type),
                                section_fields_html
                            )
                        });
                    children_html.push_str(&section_html);
                }
            } else if let Some(text_val) = value.get("value").and_then(|v| v.as_str()) {
                let raw_fmt = value
                    .get("format")
                    .and_then(|v| v.as_str())
                    .unwrap_or("plain_text");
                let filtered = FilterPipeline::for_format(raw_fmt).process(text_val);
                children_html.push_str(&format!(
                    "<div class=\"field field-{}\">{}</div>",
                    html_escape(name),
                    filtered
                ));
            } else if !value.is_object() && !value.is_array() && !value.is_null() {
                // Plain string, numeric or boolean field (e.g. "field_city":
                // "Portland"). The label is the one the item type declares,
                // else derived from the machine name. The separator sits inside
                // the label element, so a theme that hides the label hides it
                // too instead of leaving a bare ": true".
                let label =
                    crate::content::revision_compare::field_label(content_type_fields, name);
                let text = match value.as_str() {
                    Some(s) => s.to_string(),
                    None => value.to_string(),
                };
                let filtered = FilterPipeline::for_format("plain_text").process(&text);
                // The label and the value are the site's data, marked as such
                // in marker mode as a template's print would be.
                children_html.push_str(&format!(
                    "<div class=\"field field-{}\"><strong class=\"field__label\">{}:</strong> {}</div>",
                    html_escape(name),
                    crate::i18n::data_html(&label),
                    crate::i18n::data_markup(filtered)
                ));
            }
        }
    }
    (children_html, stylesheets, page_root)
}

/// Every file a page's File fields name that its viewer may be served, keyed
/// by file id, each `{id, url, filename, mime, size, alt}`
/// ([`crate::content::ItemService::servable_files_by_id`]).
pub(crate) type PageFiles = std::collections::HashMap<Uuid, serde_json::Value>;

/// The items a page's `RecordReference` fields point at, as the template
/// reads them (`referenced_items`): keyed by field name, one entry per stored
/// value the viewer may view, in the field's order, each
/// `{id, title, type, url, files, image}`. `files` are the referenced item's
/// own File field values the viewer may be served, each a [`PageFiles`] entry
/// whose `alt` is the referenced item's `field_alt_text`, else the file's alt
/// text, else the referenced item's title; `image` is the first of them that
/// is an `image/*` file, or null. A field with no viewable target is left out.
pub(crate) type ReferencedItems = std::collections::HashMap<String, Vec<serde_json::Value>>;

/// What a page shows of the files and items its fields point at, resolved
/// once ([`resolve_page`]): the rendered fields and the template both read it.
#[derive(Debug, Default)]
pub(crate) struct PageResolution {
    /// Every file the page may show the viewer: its own File fields' files
    /// and its referenced items' files.
    pub files: PageFiles,
    /// The `referenced_items` the template reads.
    pub references: ReferencedItems,
}

/// Resolve what `fields` point at for `viewer` ([`PageResolution`]), in a
/// fixed number of statements however many references or files there are:
///
/// - every item a `RecordReference` field names loads in one batch
///   ([`crate::content::ItemService::load_many`], none when cached), and
///   only the ones the viewer may view are kept, under the item access rule
///   and with the fields the viewer may not view dropped, decided for the
///   whole batch ([`crate::content::ItemService::filter_viewable`]);
/// - the files of the page's File fields and of those items' File fields
///   resolve together in one lookup through the rule `/files/{path}` applies
///   ([`crate::content::ItemService::servable_files_by_id`]): a file the
///   viewer may not be served is left out, for a referenced item exactly as
///   for the page's own fields.
///
/// No query is made when no such field has a value. A failed lookup is
/// logged and resolves nothing, so the page renders without it rather than
/// failing.
pub(crate) async fn resolve_page(
    state: &AppState,
    viewer: &UserContext,
    fields: &serde_json::Value,
    content_type_fields: &[trovato_sdk::types::FieldDefinition],
) -> PageResolution {
    // The stored ids of each RecordReference field, in field order.
    let reference_fields: Vec<(String, Vec<Uuid>)> = content_type_fields
        .iter()
        .filter(|d| {
            matches!(
                d.field_type,
                trovato_sdk::types::FieldType::RecordReference(_)
            )
        })
        .filter_map(|d| {
            let ids = crate::content::file_refs::uuid_values(fields.get(&d.field_name));
            (!ids.is_empty()).then(|| (d.field_name.clone(), ids))
        })
        .collect();
    let all_ids: Vec<Uuid> = reference_fields
        .iter()
        .flat_map(|(_, ids)| ids.iter().copied())
        .collect();

    // The referenced items the viewer may view. The viewer passed the access
    // check for the page's own item, which says nothing about the items it
    // points at: a reference to a draft must not show that draft.
    let referenced: std::collections::HashMap<Uuid, crate::models::Item> = if all_ids.is_empty() {
        std::collections::HashMap::new()
    } else {
        match state.items().load_many(&all_ids).await {
            Ok(items) => state
                .items()
                .filter_viewable(items, viewer, "view")
                .await
                .into_iter()
                .map(|item| (item.id, item))
                .collect(),
            Err(e) => {
                tracing::warn!(error = %e, "failed to resolve reference fields");
                std::collections::HashMap::new()
            }
        }
    };

    // The File field definitions of each referenced type, looked up once.
    let mut definitions: std::collections::HashMap<
        String,
        Vec<trovato_sdk::types::FieldDefinition>,
    > = std::collections::HashMap::new();
    for item in referenced.values() {
        if !definitions.contains_key(&item.item_type) {
            let fields = state
                .content_types()
                .get(&item.item_type)
                .map(|ct| ct.fields.clone())
                .unwrap_or_default();
            definitions.insert(item.item_type.clone(), fields);
        }
    }

    // One lookup for every file the page and its referenced items name.
    let mut file_ids = crate::content::file_refs::file_field_ids_in(fields, content_type_fields);
    for item in referenced.values() {
        file_ids.extend(crate::content::file_refs::file_field_ids_in(
            &item.fields,
            &definitions[&item.item_type],
        ));
    }
    file_ids.sort();
    file_ids.dedup();
    let files = if file_ids.is_empty() {
        PageFiles::new()
    } else {
        let storage = state.files().storage();
        state
            .items()
            .servable_files_by_id(&file_ids, |uri| storage.public_url(uri), viewer)
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, "failed to resolve file fields");
                PageFiles::new()
            })
    };

    // Each viewable target's entry, built once however often it is named.
    let entries: std::collections::HashMap<Uuid, serde_json::Value> = referenced
        .values()
        .map(|item| {
            (
                item.id,
                referenced_item_entry(item, &definitions[&item.item_type], &files),
            )
        })
        .collect();
    let references = reference_fields
        .into_iter()
        .filter_map(|(field_name, ids)| {
            let entries: Vec<serde_json::Value> = ids
                .iter()
                .filter_map(|id| entries.get(id).cloned())
                .collect();
            (!entries.is_empty()).then_some((field_name, entries))
        })
        .collect();

    PageResolution { files, references }
}

/// One referenced item as the template reads it (see [`ReferencedItems`]):
/// `{id, title, type, url, files, image}`, its files those of `files` its own
/// File fields name, in field order.
fn referenced_item_entry(
    item: &crate::models::Item,
    definitions: &[trovato_sdk::types::FieldDefinition],
    files: &PageFiles,
) -> serde_json::Value {
    // The media item's own alt text, which its editors keep, before the file
    // record's, before the title.
    let item_alt = item
        .fields
        .get("field_alt_text")
        .and_then(|v| {
            v.as_str()
                .or_else(|| v.get("value").and_then(|v| v.as_str()))
        })
        .map(str::trim)
        .filter(|a| !a.is_empty());
    let entries: Vec<serde_json::Value> = definitions
        .iter()
        .filter(|d| matches!(d.field_type, trovato_sdk::types::FieldType::File))
        .flat_map(|d| crate::content::file_refs::file_field_ids(item.fields.get(&d.field_name)))
        .filter_map(|id| files.get(&id).cloned())
        .map(|mut file| {
            let file_alt = file
                .get("alt")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|a| !a.is_empty())
                .map(str::to_string);
            let alt = item_alt
                .map(str::to_string)
                .or(file_alt)
                .unwrap_or_else(|| item.title.clone());
            if let Some(obj) = file.as_object_mut() {
                obj.insert("alt".to_string(), serde_json::Value::String(alt));
            }
            file
        })
        .collect();
    let image = entries
        .iter()
        .find(|f| {
            f.get("mime")
                .and_then(|m| m.as_str())
                .is_some_and(|m| m.starts_with("image/"))
        })
        .cloned()
        .unwrap_or(serde_json::Value::Null);
    serde_json::json!({
        "id": item.id,
        "title": item.title,
        "type": item.item_type,
        "url": format!("/item/{}", item.id),
        "files": entries,
        "image": image,
    })
}

/// The HTML a `RecordReference` field renders as, through the theme's
/// `elements/field--record-reference--<field>` or
/// `elements/field--record-reference` template: each target the viewer may
/// view ([`ReferencedItems`]), an image media item as its image, in the
/// image style the field's `settings.image_style` names, else the original.
/// Empty when the field has no viewable target, or the template fails (the
/// failure is logged).
fn render_reference_field(
    state: &AppState,
    field_def: &trovato_sdk::types::FieldDefinition,
    content_type_fields: &[trovato_sdk::types::FieldDefinition],
    references: &ReferencedItems,
) -> String {
    let Some(refs) = references.get(&field_def.field_name) else {
        return String::new();
    };
    let name = &field_def.field_name;
    let safe_name: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .collect();
    let suggestions = [
        format!("elements/field--record-reference--{safe_name}"),
        "elements/field--record-reference".to_string(),
    ];
    let suggestion_refs: Vec<&str> = suggestions.iter().map(String::as_str).collect();
    let Some(template) = state.theme().resolve_template(&suggestion_refs) else {
        return String::new();
    };
    let image_style = field_def
        .settings
        .get("image_style")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let mut context = tera::Context::new();
    context.insert("field_name", name);
    context.insert(
        "label",
        &crate::content::revision_compare::field_label(content_type_fields, name),
    );
    context.insert("refs", refs);
    context.insert("image_style", image_style);
    state
        .theme()
        .tera()
        .render(&template, &context)
        .unwrap_or_else(|e| {
            tracing::warn!(field = %name, error = %e, "failed to render a reference field");
            String::new()
        })
}

/// The File field values of `fields` as a template reads them
/// (`referenced_files`): keyed by field name, each the field's servable files
/// from `files`, in the field's order. A field with none is left out.
fn files_by_field(
    fields: &serde_json::Value,
    content_type_fields: &[trovato_sdk::types::FieldDefinition],
    files: &PageFiles,
) -> std::collections::HashMap<String, Vec<serde_json::Value>> {
    content_type_fields
        .iter()
        .filter(|d| matches!(d.field_type, trovato_sdk::types::FieldType::File))
        .filter_map(|d| {
            let entries: Vec<serde_json::Value> =
                crate::content::file_refs::file_field_ids(fields.get(&d.field_name))
                    .iter()
                    .filter_map(|id| files.get(id).cloned())
                    .collect();
            (!entries.is_empty()).then(|| (d.field_name.clone(), entries))
        })
        .collect()
}

/// The HTML a File field renders as: its label, then each value it stores
/// whose file is in `files` ([`render_file_value`]), in the field's order, a
/// file named twice shown twice. A file id with
/// no record, or one the viewer may not be served, is left out with one
/// `debug` line; a field left with no file renders nothing.
fn render_file_field(
    name: &str,
    content_type_fields: &[trovato_sdk::types::FieldDefinition],
    value: &serde_json::Value,
    files: &PageFiles,
    title: &str,
) -> String {
    let items: Vec<String> = crate::content::file_refs::file_field_values(Some(value))
        .into_iter()
        .filter_map(|id| {
            let file = files.get(&id);
            if file.is_none() {
                tracing::debug!(field = %name, file_id = %id, "file left out: no record, or not servable to this viewer");
            }
            file
        })
        .filter_map(|file| render_file_value(file, title))
        .map(|html| format!("<div class=\"field__item\">{html}</div>"))
        .collect();
    if items.is_empty() {
        return String::new();
    }
    let label = crate::content::revision_compare::field_label(content_type_fields, name);
    format!(
        "<div class=\"field field--file field-{}\"><strong class=\"field__label\">{}:</strong>{}</div>",
        html_escape(name),
        crate::i18n::data_html(&label),
        items.concat()
    )
}

/// The HTML one resolved file (`{url, filename, mime, size, alt}`) renders
/// as: an `image/*` file as `<img loading="lazy">` with the file record's alt
/// text, or `title` when it has none; anything else as a link named by its
/// filename, followed by its size. Every string is escaped, and the ones a
/// reader sees (alt text, filename, size) are marked as the site's data in
/// marker mode, as a template's print would be. `None` for an entry with no
/// URL.
fn render_file_value(file: &serde_json::Value, title: &str) -> Option<String> {
    let url = file.get("url").and_then(|v| v.as_str())?;
    let filename = file.get("filename").and_then(|v| v.as_str()).unwrap_or(url);
    let mime = file.get("mime").and_then(|v| v.as_str()).unwrap_or("");
    if mime.starts_with("image/") {
        let alt = file
            .get("alt")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .unwrap_or(title);
        return Some(format!(
            "<img src=\"{}\" alt=\"{}\" loading=\"lazy\">",
            html_escape(url),
            crate::i18n::data_html(alt)
        ));
    }
    let size = file
        .get("size")
        .and_then(serde_json::Value::as_i64)
        .map(|bytes| {
            format!(
                " <span class=\"field__file-size\">({})</span>",
                crate::i18n::data_html(&human_size(bytes))
            )
        })
        .unwrap_or_default();
    Some(format!(
        "<a href=\"{}\" type=\"{}\">{}</a>{size}",
        html_escape(url),
        html_escape(mime),
        crate::i18n::data_html(filename)
    ))
}

/// A byte count as a reader says it: `512 B`, `4.2 KB`, `1.3 MB`, `2.0 GB`.
fn human_size(bytes: i64) -> String {
    const UNITS: [&str; 3] = ["KB", "MB", "GB"];
    if bytes < 1024 {
        return format!("{} B", bytes.max(0));
    }
    // Precision lost past 2^53 bytes does not show at one decimal place.
    #[allow(clippy::cast_precision_loss)]
    let mut size = bytes as f64 / 1024.0;
    let mut unit = 0;
    while size >= 1024.0 && unit < UNITS.len() - 1 {
        size /= 1024.0;
        unit += 1;
    }
    format!("{size:.1} {}", UNITS[unit])
}

/// Whether `key` is `<name>_format` for a field `<name>` the item type declares
/// as text, which makes it that field's text format rather than a field.
fn is_text_format_key(
    content_type_fields: &[trovato_sdk::types::FieldDefinition],
    key: &str,
) -> bool {
    key.strip_suffix("_format").is_some_and(|name| {
        content_type_fields.iter().any(|f| {
            f.field_name == name
                && matches!(
                    f.field_type,
                    trovato_sdk::types::FieldType::Text { .. }
                        | trovato_sdk::types::FieldType::TextLong
                )
        })
    })
}

/// The HTML one stored Link value renders as: an `<a>` tag when its `uri`
/// still passes [`crate::content::field_value::is_valid_link_uri`] (a value written straight
/// to the database, bypassing the check, renders as escaped text instead,
/// never as an `href`), an item reference shown at its Live alias when it has
/// one, and `target="_blank" rel="noopener noreferrer"` only when `new_tab`.
fn render_link_value(
    value: &serde_json::Value,
    aliases: &std::collections::HashMap<String, String>,
) -> Option<String> {
    let uri = value.get("uri").and_then(|v| v.as_str())?;
    let title = value.get("title").and_then(|v| v.as_str()).unwrap_or(uri);
    if !crate::content::field_value::is_valid_link_uri(uri) {
        return Some(html_escape(title));
    }
    let href = aliases.get(uri).map_or(uri, String::as_str);
    let new_tab = value
        .get("new_tab")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let attrs = if new_tab {
        " target=\"_blank\" rel=\"noopener noreferrer\""
    } else {
        ""
    };
    Some(format!(
        "<a href=\"{}\"{attrs}>{}</a>",
        html_escape(href),
        html_escape(title)
    ))
}

/// The HTML one stored Telephone value renders as: a `tel:` link to its
/// `e164` form, or else, when it has none (a national number, entered with no
/// country prefix), to the entered digits as they were dialled: a `+` is
/// kept only when the entered value began with one, since prefixing a
/// national number such as `0583 123456` with `+` would dial a different
/// destination from the one shown.
fn render_telephone_value(value: &serde_json::Value) -> Option<String> {
    let entered = value.get("value").and_then(|v| v.as_str())?;
    let href = value
        .get("e164")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let plus = if entered.trim_start().starts_with('+') {
                "+"
            } else {
                ""
            };
            let digits: String = entered.chars().filter(char::is_ascii_digit).collect();
            format!("{plus}{digits}")
        });
    Some(format!(
        "<a href=\"tel:{}\">{}</a>",
        html_escape(&href),
        html_escape(entered)
    ))
}

/// Render the assistant launcher for every scope that applies to this item type.
///
/// Returns an empty string when no scope claims the type, which is the common
/// case: the launcher is opt-in per content type, declared by the plugin that
/// owns the scope.
fn render_item_launchers(
    state: &AppState,
    page_context: &tera::Context,
    item_type: &str,
    item_id: Uuid,
) -> String {
    let scopes = state.assistant_scopes().scopes_for_item_type(item_type);
    if scopes.is_empty() {
        return String::new();
    }

    let mut html = String::new();
    for registered in scopes {
        let mut context = tera::Context::new();
        context.insert(
            "assistant_enabled",
            &page_context
                .get("assistant_enabled")
                .and_then(|value| value.as_bool())
                .unwrap_or(false),
        );
        // Only what the viewer may open: `assistant_scopes` is already filtered
        // to this viewer's permissions.
        let permitted = page_context
            .get("assistant_scopes")
            .and_then(|value| value.as_object())
            .is_some_and(|scopes| scopes.contains_key(&registered.scope.name));
        if !permitted {
            continue;
        }
        context.insert("scope", &registered.scope.name);
        context.insert("scope_id", &item_id.to_string());
        context.insert(
            "assistant_label",
            &format!("Configure with AI: {}", registered.scope.label),
        );
        if let Ok(rendered) = state
            .theme()
            .tera()
            .render("assistant/launcher.html", &context)
        {
            html.push_str(rendered.trim());
        }
    }
    html
}

/// Display add item form.
async fn add_item_form(
    State(state): State<AppState>,
    session: Session,
    Path(item_type): Path<String>,
) -> Result<Response, AppError> {
    let user = get_user_context(&session, &state).await;

    let permission = format!("create {item_type} content");
    if !user.can(&permission) {
        return Err(super::helpers::refusal_for(&user, "Access denied"));
    }
    let content_type = state
        .content_types()
        .get(&item_type)
        .ok_or_else(|| AppError::not_found("content type"))?;

    item_form_page(
        &state,
        &session,
        &user,
        &content_type,
        None,
        None,
        &[],
        None,
    )
    .await
}

/// The item form page, inside the site theme: the form built through the
/// pipeline, showing `posted` and `errors` when a submission failed (422),
/// or `posted` under `preview_html` when it asked for a preview.
#[allow(clippy::too_many_arguments)]
async fn item_form_page(
    state: &AppState,
    session: &Session,
    user: &UserContext,
    content_type: &trovato_sdk::types::ContentTypeDefinition,
    item: Option<&crate::models::Item>,
    posted: Option<&crate::content::submission::PostedForm>,
    errors: &[crate::form::ValidationError],
    preview_html: Option<String>,
) -> Result<Response, AppError> {
    let (action, heading, extra) = match item {
        Some(item) => {
            let mut extra = super::item_form::stage_element(state, user, item).await;
            extra.extend(
                super::item_form::delete_link_element(
                    state,
                    user,
                    item,
                    &format!("/item/{}/delete", item.id),
                    &crate::i18n::text("Delete", &[]),
                )
                .await,
            );
            (
                format!("/item/{}/edit", item.id),
                format!("Edit: {}", item.title),
                extra,
            )
        }
        None => (
            format!("/item/add/{}", content_type.machine_name),
            format!("Create {}", content_type.label),
            Vec::new(),
        ),
    };

    let mut form = super::item_form::build(
        state,
        session,
        user,
        content_type,
        item,
        &action,
        extra,
        preview_html.is_some(),
    )
    .await
    .map_err(|e| AppError::internal_ctx(e, "build item form"))?;
    if let Some(posted) = posted {
        super::item_form::redisplay(&mut form, posted);
    }
    let form_html = state
        .theme()
        .render_form_with_errors(&form, errors)
        .map_err(|e| AppError::internal_ctx(e, "render item form"))?;

    let mut context = tera::Context::new();
    context.insert("title", &heading);
    context.insert("form_html", &form_html);
    if let Some(preview_html) = &preview_html {
        context.insert("preview_html", preview_html);
    }
    if let Some(item) = item
        && let Some(lock) = take_edit_lock(state, user, item.id).await
    {
        context.insert("content_lock", &lock);
    }
    super::helpers::inject_site_context(state, session, &mut context, &action).await;
    let html = state
        .theme()
        .tera()
        .render("item-form.html", &context)
        .map_err(|e| AppError::internal_ctx(anyhow::Error::from(e), "render item form page"))?;

    let status = if errors.is_empty() {
        StatusCode::OK
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    Ok((status, Html(html)).into_response())
}

/// The field map a submission writes, or the response that refuses it.
///
/// A form body goes through the pipeline (`item_form::process`: CSRF, the
/// form state, the submission builder, `tap_form_validate`); a refusal
/// re-renders the form with its errors. A JSON body keeps its contract: the
/// `X-CSRF-Token` header, and `fields` sent as is.
enum Submitted {
    /// Save this, then (for a form) dispatch `tap_form_submit` for this state.
    Fields(Option<serde_json::Value>, Option<crate::form::FormState>),
    /// The form, re-rendered with what refused it, or under a preview of
    /// what was submitted: a page to answer with, and nothing to save.
    Refused(Response),
}

/// Give a plugin that owns an undeclared `fields` key (scheduled publishing's
/// `field_publish_on`, for one) the same refusal on the JSON item API that
/// `tap_form_validate` gives the HTML form, so the form is not the only guard.
/// `item_id` is the item being updated, `None` on create.
async fn validate_json_fields(
    state: &AppState,
    user: &UserContext,
    content_type: &trovato_sdk::types::ContentTypeDefinition,
    request: &ItemSubmission,
    item_id: Option<Uuid>,
) -> Result<(), AppError> {
    let Some(fields) = request
        .fields
        .as_ref()
        .and_then(serde_json::Value::as_object)
    else {
        return Ok(());
    };
    let errors = state
        .forms()
        .validate_fields(
            &content_type.machine_name,
            fields,
            item_id,
            &super::item_form::tap_state(state, user),
        )
        .await;
    match errors.first() {
        Some(first) => Err(AppError::bad_request(first.message.clone())),
        None => Ok(()),
    }
}

async fn submitted_fields(
    state: &AppState,
    session: &Session,
    headers: &HeaderMap,
    user: &UserContext,
    content_type: &trovato_sdk::types::ContentTypeDefinition,
    item: Option<&crate::models::Item>,
    request: &ItemSubmission,
) -> Result<Submitted, AppError> {
    let Some(ref posted) = request.posted else {
        crate::routes::helpers::require_csrf_header(session, headers)
            .await
            .map_err(|_| AppError::forbidden("Invalid or missing CSRF token"))?;
        check_json_fields(content_type, request.fields.as_ref(), item, user)?;
        validate_json_fields(state, user, content_type, request, item.map(|i| i.id)).await?;
        return Ok(Submitted::Fields(request.fields.clone(), None));
    };
    match super::item_form::process(state, session, user, content_type, item, posted).await {
        // A preview: the submission rendered above the form shown again,
        // and nothing saved.
        Ok((_, fields)) if super::item_form::wants_preview(posted) => {
            let title = posted.get("title").unwrap_or_default().trim().to_string();
            let preview = super::item_form::render_preview(
                state,
                user,
                content_type,
                &title,
                &fields,
                "/item",
            )
            .await;
            Ok(Submitted::Refused(
                item_form_page(
                    state,
                    session,
                    user,
                    content_type,
                    item,
                    Some(posted),
                    &[],
                    Some(preview),
                )
                .await?,
            ))
        }
        Ok((form_state, fields)) => Ok(Submitted::Fields(
            Some(serde_json::Value::Object(fields)),
            Some(form_state),
        )),
        Err(crate::form::ProcessError::Csrf) => {
            Err(AppError::forbidden("Invalid or missing CSRF token"))
        }
        Err(crate::form::ProcessError::Invalid(errors)) => Ok(Submitted::Refused(
            item_form_page(
                state,
                session,
                user,
                content_type,
                item,
                Some(posted),
                &errors,
                None,
            )
            .await?,
        )),
    }
}

/// Check a JSON body's `fields` with the reading the forms use
/// (`content::field_value::check_json`): every declared field the body changes
/// must be a shape its type reads, and a long text's format one this user may
/// use. A 400 names every refusal. A field the body sends as already stored is
/// not checked, so an item a plugin wrote in another shape stays saveable.
fn check_json_fields(
    content_type: &trovato_sdk::types::ContentTypeDefinition,
    fields: Option<&serde_json::Value>,
    item: Option<&crate::models::Item>,
    user: &UserContext,
) -> Result<(), AppError> {
    let Some(sent) = fields.and_then(serde_json::Value::as_object) else {
        return Ok(());
    };
    let refused = crate::content::field_value::check_json_fields(
        &content_type.fields,
        sent,
        item.and_then(|i| i.fields.as_object()),
        &crate::content::submission::permitted_text_formats(user),
    );
    if refused.is_empty() {
        Ok(())
    } else {
        Err(AppError::bad_request(refused.join(" ")))
    }
}

/// Where a browser lands after saving an item through a form: the item's own
/// page, at its alias when it has one, with `message` (`{type}` and `{title}`
/// filled in) shown there. Drupal lands on the saved post the same way.
pub(crate) async fn saved_landing(
    state: &AppState,
    session: &Session,
    content_type: &trovato_sdk::types::ContentTypeDefinition,
    item: &crate::models::Item,
    message: &'static str,
) -> Response {
    let msg = crate::i18n::UiMessage::new(message)
        .arg("type", content_type.label.clone())
        .arg("title", item.title.clone());
    super::flash::set(session, super::flash::Level::Status, msg).await;
    axum::response::Redirect::to(&super::helpers::item_path(state, item.id).await).into_response()
}

/// Create a new item.
async fn create_item(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Extension(lang): Extension<ResolvedLanguage>,
    Path(item_type): Path<String>,
    request: ItemSubmission,
) -> Result<Response, AppError> {
    let user = get_user_context(&session, &state).await;

    // Check permission
    let permission = format!("create {item_type} content");
    if !user.can(&permission) {
        return Err(super::helpers::refusal_for(&user, "Access denied"));
    }

    // Check content type exists
    let Some(content_type) = state.content_types().get(&item_type) else {
        return Err(AppError::not_found("content type"));
    };

    let (fields, form_state) = match submitted_fields(
        &state,
        &session,
        &headers,
        &user,
        &content_type,
        None,
        &request,
    )
    .await?
    {
        Submitted::Fields(fields, form_state) => (fields, form_state),
        Submitted::Refused(page) => return Ok(page),
    };

    let language = lang.0;
    // No stage: the default stage. Another is a move from the default, which
    // the service decides.
    let stage_id = request.requested_stage()?;

    // A create needs a title; on the JSON path this was previously enforced by
    // serde's required field, so the error is kept a 400 either way.
    let title = request
        .title
        .as_deref()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .ok_or_else(|| AppError::bad_request("Title is required"))?;
    check_title_length(&title)?;

    let publishing = form_publishing(&state, &request).await?;
    let input = CreateItem {
        item_type: item_type.clone(),
        title,
        author_id: publishing.author_id.unwrap_or(user.id),
        status: request.status,
        promote: publishing.promote,
        sticky: publishing.sticky,
        fields,
        stage_id,
        language: Some(language),
        log: request.log.clone(),
    };

    // An empty box takes the author's own default, as no field does.
    let retention = request.retention()?.flatten();
    let item = state
        .items()
        .create_retained(
            input,
            publishing.created,
            request.moderation_state.as_deref(),
            retention,
            &user,
        )
        .await
        .map_err(|e| write_error(e, "create item"))?;

    if let Some(mode) = request.comment_mode.as_deref() {
        state
            .items()
            .set_comment_mode(item.id, mode, &user)
            .await
            .map_err(|e| write_error(e, "set item comment status"))?;
    }

    if let Some(posted) = request.posted.as_ref() {
        super::item_form::apply_menu(&state, &session, &user, &item, posted).await;
    }
    super::item_form::apply_url_alias(&state, &item, request.url_alias.as_deref(), true, false)
        .await;

    if let (Some(form_state), Some(posted)) = (form_state, request.posted.as_ref()) {
        state
            .forms()
            .submitted(
                &form_state,
                posted,
                Some(item.id),
                &super::item_form::tap_state(&state, &user),
            )
            .await;
    }

    // A browser's form lands on the new item with the message; an API
    // client gets the item as JSON, as it always has.
    if request.posted.is_some() {
        return Ok(saved_landing(
            &state,
            &session,
            &content_type,
            &item,
            "{type} {title} has been created.",
        )
        .await);
    }

    Ok(Json(ItemResponse {
        id: item.id,
        title: item.title,
        item_type: item.item_type,
        status: item.status,
    })
    .into_response())
}

/// The entity type an item's edit lock is taken on.
const LOCK_ENTITY: &str = "item";

/// The edit lock service, while `trovato_content_locking` is enabled.
fn edit_locks(state: &AppState) -> Option<&crate::services::content_lock::ContentLockService> {
    state
        .content_lock()
        .filter(|_| state.is_plugin_enabled("trovato_content_locking"))
        .map(AsRef::as_ref)
}

/// The edit lock on an item, as its edit form shows it.
#[derive(Debug, Serialize)]
pub(crate) struct EditLockView {
    /// The item's id, the lock's `entity_id`.
    entity_id: String,
    /// The viewer holds it (the form keeps it alive); otherwise another
    /// editor does.
    mine: bool,
    /// The other editor's name.
    holder: Option<String>,
    /// When the other editor's lock lapses unless they keep editing.
    expires_at: Option<i64>,
    /// The viewer may break the other editor's lock.
    can_break: bool,
}

/// Take, or report, the edit lock on `item_id` for the edit form: the viewer
/// gets it unless another editor holds it. `None` without content locking.
pub(crate) async fn take_edit_lock(
    state: &AppState,
    user: &UserContext,
    item_id: Uuid,
) -> Option<EditLockView> {
    let locks = edit_locks(state)?;
    let entity_id = item_id.to_string();
    match locks.acquire(LOCK_ENTITY, &entity_id, user.id).await {
        Ok(true) => Some(EditLockView {
            entity_id,
            mine: true,
            holder: None,
            expires_at: None,
            can_break: false,
        }),
        Ok(false) => {
            let lock = locks.check(LOCK_ENTITY, &entity_id).await.ok().flatten()?;
            let holder = match state.users().find_by_id(lock.user_id).await {
                Ok(Some(holder)) => holder.name,
                _ => "another editor".to_string(),
            };
            Some(EditLockView {
                entity_id,
                mine: false,
                holder: Some(holder),
                expires_at: Some(lock.expires_at),
                can_break: user.can("break content lock"),
            })
        }
        Err(e) => {
            tracing::warn!(error = %e, "failed to take an edit lock");
            None
        }
    }
}

/// What a save refused by another editor's lock is told.
pub(crate) const LOCKED_MESSAGE: &str = "Another editor is editing this item. Your changes \
     were not saved; try again when they have finished, or break their lock.";

/// A 409 when another editor holds a live lock on an item this caller may
/// edit; `None` when the save may go ahead. A caller who may not edit the item
/// is told nothing here: the save refuses them as it always has.
async fn lock_conflict(state: &AppState, user: &UserContext, item_id: Uuid) -> Option<AppError> {
    locked_by_other(state, user, item_id)
        .await
        .then(|| AppError::with_status(StatusCode::CONFLICT, LOCKED_MESSAGE))
}

/// Release the caller's edit lock on an item after a save.
pub(crate) async fn release_edit_lock(state: &AppState, user: &UserContext, item_id: Uuid) {
    if let Some(locks) = edit_locks(state)
        && let Err(e) = locks
            .release(LOCK_ENTITY, &item_id.to_string(), user.id)
            .await
    {
        tracing::warn!(error = %e, "failed to release the edit lock after a save");
    }
}

/// Whether another editor holds a live lock on an item this caller may edit.
pub(crate) async fn locked_by_other(state: &AppState, user: &UserContext, item_id: Uuid) -> bool {
    locked_by_other_inner(state, user, item_id).await.is_some()
}

async fn locked_by_other_inner(state: &AppState, user: &UserContext, item_id: Uuid) -> Option<()> {
    let locks = edit_locks(state)?;
    let lock = locks
        .check(LOCK_ENTITY, &item_id.to_string())
        .await
        .ok()
        .flatten()?;
    if lock.user_id == user.id {
        return None;
    }
    let item = state.items().load(item_id).await.ok().flatten()?;
    if !state
        .items()
        .check_access(&item, "edit", user)
        .await
        .unwrap_or(false)
    {
        return None;
    }
    Some(())
}

/// Refuse a title longer than [`crate::content::MAX_TITLE_LENGTH`], as the
/// MCP tools do.
pub(crate) fn check_title_length(title: &str) -> Result<(), AppError> {
    if title.len() > crate::content::MAX_TITLE_LENGTH {
        return Err(AppError::bad_request(format!(
            "Title exceeds maximum length of {} characters",
            crate::content::MAX_TITLE_LENGTH
        )));
    }
    Ok(())
}

/// The JSON API's read gate, the MCP tools' too: `access content`, refused
/// 401 to an anonymous caller and 403 to a signed-in one.
fn require_access_content(user: &UserContext) -> Result<(), AppError> {
    if user.can("access content") {
        Ok(())
    } else {
        Err(super::helpers::refusal_for(
            user,
            "Permission required: access content",
        ))
    }
}

/// The publishing options a form submission asked for; nothing for a JSON
/// body, which sets none of them. A named author who is not a user, or an
/// authored on time that does not parse, is a 400 naming the problem.
async fn form_publishing(
    state: &AppState,
    request: &ItemSubmission,
) -> Result<super::item_form::Publishing, AppError> {
    let Some(posted) = request.posted.as_ref() else {
        return Ok(super::item_form::Publishing::default());
    };
    super::item_form::requested_publishing(state, posted)
        .await
        .map_err(|errors| {
            let messages: Vec<String> = errors.into_iter().map(|e| e.message).collect();
            AppError::bad_request(messages.join(" "))
        })
}

/// Display edit item form.
async fn edit_item_form(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    let user = get_user_context(&session, &state).await;
    // In a stage the form edits the stage's version of the item (B441).
    let stage = super::helpers::viewer_stage(&state, &user, &session).await;

    let item = state
        .items()
        .load_in_stage(id, stage)
        .await
        .map_err(|e| AppError::internal_ctx(e, "load item"))?
        .ok_or_else(|| AppError::not_found("Item"))?;

    // A user who may not edit the item is refused as the item page and the
    // revision pages refuse: 404 when they may not see it either, so a 403
    // never confirms that an unseen item exists, and 403 when they may. One
    // who may edit gets the form even without a view grant, as an author
    // with `edit own content` on their own unpublished item does.
    let items = state.items();
    if !items
        .check_access(&item, "edit", &user)
        .await
        .unwrap_or(false)
    {
        if !items
            .check_access(&item, "view", &user)
            .await
            .unwrap_or(false)
        {
            return Err(AppError::not_found("Item"));
        }
        return Err(super::helpers::refusal_for(&user, "Access denied"));
    }

    let content_type = state
        .content_types()
        .get(&item.item_type)
        .ok_or_else(|| AppError::not_found("content type"))?;

    item_form_page(
        &state,
        &session,
        &user,
        &content_type,
        Some(&item),
        None,
        &[],
        None,
    )
    .await
}

/// Update an existing item.
async fn update_item(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    request: ItemSubmission,
) -> Result<Response, AppError> {
    let user = get_user_context(&session, &state).await;
    // A save in a stage is a revision of the item pending in that stage
    // (B441), built over the stage's version of it.
    let stage = super::helpers::write_stage(&state, &user, &session)
        .await
        .map_err(
            |e| match e.downcast_ref::<super::helpers::StageWriteRefused>() {
                Some(refused) => AppError::conflict(refused.0),
                None => AppError::internal_ctx(e, "read the stage of the save"),
            },
        )?;
    // The stage's version of the item; the overlay keeps the row's own stage.
    let stored = state
        .items()
        .load_in_stage(id, stage)
        .await
        .map_err(|e| AppError::internal_ctx(e, "load item"))?
        .ok_or_else(|| AppError::not_found_id("item", id))?;
    let row_stage = stored.stage_id;

    // A form body is built over the stored fields, so it needs the item and its
    // type; a JSON body is sent as is.
    let (fields, form_state) = if request.posted.is_some() {
        let content_type = state
            .content_types()
            .get(&stored.item_type)
            .ok_or_else(|| AppError::not_found("content type"))?;
        match submitted_fields(
            &state,
            &session,
            &headers,
            &user,
            &content_type,
            Some(&stored),
            &request,
        )
        .await?
        {
            Submitted::Fields(fields, form_state) => (fields, form_state),
            Submitted::Refused(page) => return Ok(page),
        }
    } else {
        crate::routes::helpers::require_csrf_header(&session, &headers)
            .await
            .map_err(|_| AppError::forbidden("Invalid or missing CSRF token"))?;
        // The stored item (cached) says which fields the body changes. A missing
        // item or type, or a user who may not edit it, is the service's 404 or
        // 403 to give, before anything about the body is said.
        if request.fields.is_some()
            && let Ok(Some(stored)) = state.items().load_in_stage(id, stage).await
            && let Some(content_type) = state.content_types().get(&stored.item_type)
            && state
                .items()
                .check_access(&stored, "edit", &user)
                .await
                .unwrap_or(false)
        {
            check_json_fields(&content_type, request.fields.as_ref(), Some(&stored), &user)?;
            // Same refusal a plugin's `tap_form_validate` gives the HTML form,
            // for the field(s) it owns.
            validate_json_fields(&state, &user, &content_type, &request, Some(id)).await?;
        }
        (request.fields.clone(), None)
    };
    let stage_id = request.requested_stage()?;
    let publishing = form_publishing(&state, &request).await?;
    if let Some(title) = &request.title {
        check_title_length(title)?;
    }

    let input = UpdateItem {
        author_id: publishing.author_id,
        created: publishing.created,
        stage_id,
        title: request.title.clone(),
        status: request.status,
        promote: publishing.promote,
        sticky: publishing.sticky,
        fields,
        log: request.log.clone(),
    };

    // Another editor's lock refuses the save; the caller's own is let go once
    // the save lands.
    if let Some(refusal) = lock_conflict(&state, &user, id).await {
        return Err(refusal);
    }

    // Naming the stage the item is already on is no move (the service clears
    // it), so it does not make a stage save a Live one here either.
    let moves = input.stage_id.is_some_and(|to| to != row_stage);
    // The window is on the item row, so a stage's own edit of a Live item
    // leaves it. Set before the save, so its new revision carries it.
    if let Some(days) = request.retention()?
        && stage.is_none_or(|s| s == crate::models::stage::LIVE_STAGE_ID)
    {
        state
            .items()
            .set_retention(id, days, &user)
            .await
            .map_err(|e| write_error(e, "set item retention"))?;
    }
    match state
        .items()
        .update_moderated_in(id, input, request.moderation_state.as_deref(), stage, &user)
        .await
    {
        Ok(Some(item)) => {
            release_edit_lock(&state, &user, id).await;
            // A stage revision's item carries the stage, so the alias and a
            // new menu link are written on the stage, never on Live.
            let staged_revision = stage.is_some()
                && !moves
                && Some(row_stage) != stage
                && Some(item.stage_id) == stage;
            super::item_form::apply_url_alias(
                &state,
                &item,
                request.url_alias.as_deref(),
                false,
                staged_revision,
            )
            .await;

            // The comment setting is on the item row, not revisioned: a stage
            // edit of a Live item leaves it as it is.
            if let Some(mode) = request.comment_mode.as_deref().filter(|_| !staged_revision) {
                state
                    .items()
                    .set_comment_mode(item.id, mode, &user)
                    .await
                    .map_err(|e| write_error(e, "set item comment status"))?;
            }

            if let Some(posted) = request.posted.as_ref() {
                super::item_form::apply_menu(&state, &session, &user, &item, posted).await;
            }

            if let (Some(form_state), Some(posted)) = (form_state, request.posted.as_ref()) {
                state
                    .forms()
                    .submitted(
                        &form_state,
                        posted,
                        Some(item.id),
                        &super::item_form::tap_state(&state, &user),
                    )
                    .await;
            }

            if request.posted.is_some()
                && let Some(content_type) = state.content_types().get(&item.item_type)
            {
                return Ok(saved_landing(
                    &state,
                    &session,
                    &content_type,
                    &item,
                    "{type} {title} has been updated.",
                )
                .await);
            }

            Ok(Json(ItemResponse {
                id: item.id,
                title: item.title,
                item_type: item.item_type,
                status: item.status,
            })
            .into_response())
        }
        Ok(None) => Err(AppError::not_found_id("item", id)),
        Err(e) => Err(write_error(e, "update item")),
    }
}

/// The form the delete confirmation page posts.
const ITEM_DELETE_FORM_ID: &str = "item_delete";

/// The signed-in viewer and the item they may delete, or the page refusing
/// them: the login page for an anonymous visitor, a 404 for an item they may
/// not see, a 403 for one they see but may not delete. The confirmation page
/// and its POST both start here.
async fn item_for_delete(
    state: &AppState,
    session: &Session,
    id: Uuid,
) -> Result<(UserContext, crate::models::Item), Response> {
    let user = super::helpers::require_login(state, session).await?;
    let viewer = super::helpers::user_context_for(state, &user).await;
    let Some(item) = state.items().load(id).await.ok().flatten() else {
        return Err(super::helpers::render_not_found());
    };
    let items = state.items();
    if items
        .check_access(&item, "delete", &viewer)
        .await
        .unwrap_or(false)
    {
        return Ok((viewer, item));
    }
    if items
        .check_access(&item, "view", &viewer)
        .await
        .unwrap_or(false)
    {
        Err(super::helpers::render_forbidden(
            "You are not authorized to delete this content.",
        ))
    } else {
        Err(super::helpers::render_not_found())
    }
}

/// The delete confirmation form for `item`: Delete, and Cancel back to the
/// item.
fn item_delete_form(item: &crate::models::Item, item_path: &str) -> crate::form::Form {
    crate::form::Form::new(ITEM_DELETE_FORM_ID)
        .action(format!("/item/{}/delete", item.id))
        .attribute("class", "item-delete-form")
        .element(
            "op",
            FormElement::submit("Delete")
                .attribute("class", "button--danger")
                .suffix(format!(
                    r#"<a href="{}" class="button">{}</a>"#,
                    html_escape(item_path),
                    html_escape(&crate::i18n::text("Cancel", &[]))
                ))
                .weight(100),
        )
}

/// Render the delete confirmation page for `item`, its form showing `errors`.
async fn render_item_delete_page(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    item: &crate::models::Item,
    errors: &[crate::form::ValidationError],
) -> Response {
    let item_path = super::helpers::item_path(state, item.id).await;
    let form = item_delete_form(item, &item_path);
    let form_html = match super::admin_form::render_as(state, session, viewer, form, errors).await {
        Ok(html) => html,
        Err(refusal) => return refusal,
    };
    let path = format!("/item/{}/delete", item.id);
    let mut context = tera::Context::new();
    context.insert(
        "title",
        &crate::i18n::text(
            "Are you sure you want to delete {title}?",
            &[("title", item.title.as_str())],
        ),
    );
    context.insert("item_title", &item.title);
    context.insert("item_path", &item_path);
    context.insert("form_html", &form_html);
    super::helpers::inject_site_context(state, session, &mut context, &path).await;
    let template = state
        .theme()
        .resolve_template(&["item-delete"])
        .unwrap_or_else(|| "item-delete.html".to_string());
    let status = if errors.is_empty() {
        StatusCode::OK
    } else {
        StatusCode::UNPROCESSABLE_ENTITY
    };
    match state.theme().tera().render(&template, &context) {
        Ok(html) => (status, Html(html)).into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to render the item delete page");
            super::helpers::render_server_error("Failed to render the page")
        }
    }
}

/// Ask before deleting an item: Drupal's `node/N/delete`, for the author who
/// may delete their own post as well as for an administrator. Deleting is
/// never one click; the page's form posts to the same address.
///
/// GET /item/{id}/delete
async fn delete_item_page(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
) -> Response {
    match item_for_delete(&state, &session, id).await {
        Ok((viewer, item)) => render_item_delete_page(&state, &session, &viewer, &item, &[]).await,
        Err(refusal) => refusal,
    }
}

/// Delete an item.
///
/// POST /item/{id}/delete. The confirmation page's form (its own token)
/// deletes and lands on the front page with the message; a request with the
/// `X-CSRF-Token` header and no form body is the JSON API, answered as
/// before.
async fn delete_item(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<Uuid>,
    request: axum::extract::Request,
) -> Result<Response, AppError> {
    let is_form = headers
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| {
            v.to_ascii_lowercase()
                .starts_with("application/x-www-form-urlencoded")
        });
    if is_form {
        let Form(pairs) =
            <Form<Vec<(String, String)>> as axum::extract::FromRequest<_>>::from_request(
                request, &state,
            )
            .await
            .map_err(|e| AppError::bad_request(format!("invalid form body: {e}")))?;
        return Ok(delete_item_confirmed(&state, &session, id, PostedForm(pairs)).await);
    }

    let user = get_user_context(&session, &state).await;

    // Verify CSRF token from header
    crate::routes::helpers::require_csrf_header(&session, &headers)
        .await
        .map_err(|_| AppError::forbidden("Invalid or missing CSRF token"))?;

    match state.items().delete(id, &user).await {
        Ok(true) => Ok(Json(serde_json::json!({"deleted": true})).into_response()),
        Ok(false) => Err(AppError::not_found_id("item", id)),
        Err(e) => {
            let msg = e.to_string();
            if msg.contains("access denied") {
                Err(super::helpers::refusal_for(&user, "Access denied"))
            } else {
                Err(AppError::internal_ctx(e, "delete item"))
            }
        }
    }
}

/// The confirmation page's POST: check its form and token, delete, and land
/// on the front page with "{type} {title} has been deleted.", as Drupal does.
async fn delete_item_confirmed(
    state: &AppState,
    session: &Session,
    id: Uuid,
    posted: PostedForm,
) -> Response {
    let (viewer, item) = match item_for_delete(state, session, id).await {
        Ok(found) => found,
        Err(refusal) => return refusal,
    };
    let form_state = match super::admin_form::check_as(
        state,
        session,
        &viewer,
        &posted,
        ITEM_DELETE_FORM_ID,
        Vec::new(),
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(Err(refusal)) => return refusal,
        Err(Ok(errors)) => {
            return render_item_delete_page(state, session, &viewer, &item, &errors).await;
        }
    };
    match state.items().delete(id, &viewer).await {
        Ok(true) => {
            state
                .forms()
                .submitted(
                    &form_state,
                    &posted,
                    None,
                    &super::item_form::tap_state(state, &viewer),
                )
                .await;
            let label = state
                .content_types()
                .get(&item.item_type)
                .map(|t| t.label.clone())
                .unwrap_or_else(|| item.item_type.clone());
            let msg = crate::i18n::UiMessage::new("{type} {title} has been deleted.")
                .arg("type", label)
                .arg("title", item.title.clone());
            super::flash::set(session, super::flash::Level::Status, msg).await;
            Redirect::to("/").into_response()
        }
        Ok(false) => super::helpers::render_not_found(),
        Err(e) => {
            tracing::error!(error = %e, item_id = %id, "failed to delete an item");
            super::helpers::render_server_error("Failed to delete the item.")
        }
    }
}

/// Load an item and the revisions a revision page asks for, as the session's
/// user, or the response that refuses them.
///
/// Every revision read route starts here: a login, then
/// [`crate::content::ItemService::load_revisions`], which holds the item to
/// `view` (404) then `edit` (403), checks every revision id against the item in
/// the path, and drops the fields the user may not view.
async fn revisions_for_session(
    state: &AppState,
    session: &Session,
    id: Uuid,
    which: RevisionSelection<'_>,
) -> Result<ItemRevisions, Response> {
    super::helpers::require_login(state, session).await?;
    let user = get_user_context(session, state).await;
    state
        .items()
        .load_revisions(id, which, &user)
        .await
        .map_err(|refusal| match refusal {
            RevisionAccess::NotFound => super::helpers::render_not_found(),
            RevisionAccess::Forbidden => super::helpers::render_forbidden(
                "You do not have permission to read this item's revision history.",
            ),
            RevisionAccess::Failed(e) => {
                tracing::error!(error = %e, item_id = %id, "failed to load revisions");
                super::helpers::render_server_error("Failed to load revisions")
            }
        })
}

/// The name of every author of `revisions`, in one query however many there
/// are. A deleted account's revisions carry the anonymous author, whose row
/// names it; an id with no row at all is shown as that author too.
async fn revision_authors(
    state: &AppState,
    revisions: &[crate::models::ItemRevision],
) -> std::collections::HashMap<Uuid, String> {
    let mut ids: Vec<Uuid> = revisions.iter().map(|r| r.author_id).collect();
    ids.sort_unstable();
    ids.dedup();
    let mut names = state.users().names_by_ids(&ids).await.unwrap_or_else(|e| {
        tracing::warn!(error = %e, "failed to load revision authors");
        std::collections::HashMap::new()
    });
    for id in ids {
        names
            .entry(id)
            .or_insert_with(|| crate::models::user::ANONYMOUS_DISPLAY_NAME.to_string());
    }
    names
}

/// Each revision's place among those saved in the same second, oldest first,
/// and how many there are: `(1, 1)` for a revision alone in its second. The
/// revision list names each revision's actions by its date to the second;
/// two saved in one second would otherwise share every name, so the list
/// adds "1 of 2" and "2 of 2". The list is newest first, so the last of a
/// second is its oldest.
fn same_second_places(revisions: &[crate::models::ItemRevision]) -> Vec<(usize, usize)> {
    let mut totals: std::collections::HashMap<i64, usize> = std::collections::HashMap::new();
    for revision in revisions {
        *totals.entry(revision.created).or_default() += 1;
    }
    let mut seen: std::collections::HashMap<i64, usize> = std::collections::HashMap::new();
    let mut places = vec![(1, 1); revisions.len()];
    for (i, revision) in revisions.iter().enumerate().rev() {
        let n = seen.entry(revision.created).or_default();
        *n += 1;
        places[i] = (*n, totals[&revision.created]);
    }
    places
}

/// A revision as the revision templates show it.
fn revision_summary(
    revision: &crate::models::ItemRevision,
    authors: &std::collections::HashMap<Uuid, String>,
    current: Option<Uuid>,
) -> serde_json::Value {
    serde_json::json!({
        "id": revision.id,
        // Unix seconds: the templates write it with `admin_time` (or
        // `admin_time_text` inside a sentence), in the viewer's timezone,
        // with seconds, since the revision actions are named by it.
        "created": revision.created,
        "title": revision.title,
        "log": revision.log,
        "author": authors.get(&revision.author_id),
        "is_current": Some(revision.id) == current,
        // The moderation state, on a revision of a moderated type.
        "state": revision
            .moderation_state
            .as_deref()
            .map(crate::content::moderation::label),
    })
}

/// List revision history for an item.
///
/// Requires authentication — revision history may contain draft titles and
/// internal log messages not intended for anonymous visitors — and answers to
/// `view` then `edit` on the item, as every revision route does.
async fn list_revisions(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
) -> Response {
    let ItemRevisions { item, revisions } =
        match revisions_for_session(&state, &session, id, RevisionSelection::All).await {
            Ok(loaded) => loaded,
            Err(refusal) => return refusal,
        };

    let authors = revision_authors(&state, &revisions).await;
    let mut rev_data: Vec<serde_json::Value> = revisions
        .iter()
        .map(|rev| revision_summary(rev, &authors, item.current_revision_id))
        .collect();
    for (row, (n, of)) in rev_data.iter_mut().zip(same_second_places(&revisions)) {
        if of > 1 {
            row["same_second"] = serde_json::json!({ "n": n.to_string(), "of": of.to_string() });
        }
    }

    // What each row offers. A revert is an edit of the item; a delete needs
    // `delete revisions` and delete access. The submit decides both again.
    let viewer = get_user_context(&session, &state).await;
    let may_revert = state
        .items()
        .check_access(&item, "edit", &viewer)
        .await
        .unwrap_or(false);
    let may_delete = state
        .items()
        .may_delete_revisions(&item, &viewer)
        .await
        .unwrap_or(false);

    // The revert form, when some row offers a Revert.
    let revertible = revisions
        .iter()
        .any(|r| Some(r.id) != item.current_revision_id);
    // Only a signed-in viewer reaches the list; its forms are built for them.
    let account = match super::helpers::require_login(&state, &session).await {
        Ok(account) => account,
        Err(refusal) => return refusal,
    };
    let compare = crate::form::Form::new(COMPARE_FORM_ID)
        .method("get")
        .action(format!("/item/{id}/revisions/compare"))
        .attribute("hidden", "hidden");
    let compare_form =
        match super::admin_form::render(&state, &session, &account, compare, &[]).await {
            Ok(html) => html,
            Err(response) => return response,
        };
    let revert_form = if may_revert && revertible {
        let form = crate::form::Form::new(REVERT_FORM_ID)
            .action(format!("/item/{id}/revisions"))
            .attribute("hidden", "hidden");
        match super::admin_form::render(&state, &session, &account, form, &[]).await {
            Ok(html) => Some(html),
            Err(response) => return response,
        }
    } else {
        None
    };

    let mut context = tera::Context::new();
    context.insert("may_revert", &may_revert);
    context.insert("may_delete", &may_delete);
    context.insert("path", &format!("/item/{id}/revisions"));
    context.insert("item_id", &id);
    context.insert("item_title", &item.title);
    context.insert("revisions", &rev_data);
    context.insert("revert_form", &revert_form);
    context.insert("revert_form_id", REVERT_FORM_ID);
    context.insert("compare_form", &compare_form);
    context.insert("compare_form_id", COMPARE_FORM_ID);

    super::helpers::render_admin_template(
        &state,
        &crate::routes::helpers::get_user_context(&session, &state).await,
        "admin/revisions.html",
        context,
    )
    .await
}

/// Preview one past revision: its title and fields, rendered as the item page
/// renders them, without dispatching a view tap or writing anything.
async fn preview_revision(
    State(state): State<AppState>,
    session: Session,
    Path((id, rev_id)): Path<(Uuid, Uuid)>,
) -> Response {
    let ItemRevisions { item, revisions } = match revisions_for_session(
        &state,
        &session,
        id,
        RevisionSelection::Ids(&[rev_id]),
    )
    .await
    {
        Ok(loaded) => loaded,
        Err(refusal) => return refusal,
    };
    let Some(revision) = revisions.first() else {
        return super::helpers::render_not_found();
    };

    let content_type_fields = state
        .content_types()
        .get(&item.item_type)
        .map(|ct| ct.fields.clone())
        .unwrap_or_default();
    let viewer = crate::routes::helpers::get_user_context(&session, &state).await;
    let (fields_html, page_stylesheets, page_root) = render_item_fields(
        &state,
        &viewer,
        &revision.fields,
        &content_type_fields,
        &item.language,
        &revision.title,
        None,
    )
    .await;
    let authors = revision_authors(&state, &revisions).await;

    let mut context = tera::Context::new();
    context.insert("path", &format!("/item/{id}/revisions/{rev_id}"));
    context.insert("item_id", &id);
    context.insert("item_title", &item.title);
    context.insert(
        "revision",
        &revision_summary(revision, &authors, item.current_revision_id),
    );
    context.insert("current_revision_id", &item.current_revision_id);
    context.insert("fields_html", &fields_html);
    context.insert("page_stylesheets", &page_stylesheets);
    if let Some(page_root) = &page_root {
        context.insert("page_root", page_root);
    }

    super::helpers::render_admin_template(&state, &viewer, "admin/revision-preview.html", context)
        .await
}

/// The latest version of a moderated item: the draft ahead of its published
/// revision, rendered as a past revision is.
///
/// `GET /item/{id}/latest`. A user who may view the item and holds edit
/// access, `view revisions` or `view latest version` reads it; anyone else who
/// may view the item is refused, and one who may not gets 404. With no draft
/// ahead, the item itself is the latest version, and the page redirects there.
async fn latest_version(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
) -> Result<Response, AppError> {
    let viewer = get_user_context(&session, &state).await;
    let items = state.items();
    let item = items
        .load(id)
        .await
        .map_err(|e| AppError::internal_ctx(e, "load item"))?
        .ok_or_else(|| AppError::not_found("Item"))?;
    if !items
        .check_access(&item, "view", &viewer)
        .await
        .unwrap_or(false)
    {
        return Err(AppError::not_found("Item"));
    }
    let may_read = viewer.can(crate::content::moderation::VIEW_LATEST_VERSION)
        || items
            .may_read_revisions(&item, &viewer)
            .await
            .unwrap_or(false);
    if !may_read {
        return Err(super::helpers::refusal_for(
            &viewer,
            "You may not read the latest version of this item.",
        ));
    }
    let Some(mut revision) = items
        .latest_version(&item, &viewer)
        .await
        .map_err(|e| AppError::internal_ctx(e, "load the latest version"))?
    else {
        return Ok(Redirect::to(&format!("/item/{id}")).into_response());
    };

    let content_type_fields = state
        .content_types()
        .get(&item.item_type)
        .map(|ct| ct.fields.clone())
        .unwrap_or_default();
    // The fields this viewer may see, as every revision page cuts them.
    if let Some(fields) = revision.fields.as_object_mut() {
        let names: Vec<String> = fields.keys().cloned().collect();
        let visible: std::collections::HashSet<String> = items
            .accessible_fields(&viewer, &item.item_type, &names, "view")
            .await
            .into_iter()
            .collect();
        fields.retain(|name, _| visible.contains(name));
    }
    let (fields_html, page_stylesheets, page_root) = render_item_fields(
        &state,
        &viewer,
        &revision.fields,
        &content_type_fields,
        &item.language,
        &revision.title,
        None,
    )
    .await;
    let authors = revision_authors(&state, std::slice::from_ref(&revision)).await;
    let latest_state = crate::content::moderation::label(crate::content::moderation::state_of(
        revision.moderation_state.as_deref(),
        revision.status,
    ))
    .to_lowercase();

    let mut context = tera::Context::new();
    context.insert("path", &format!("/item/{id}/latest"));
    context.insert("item_id", &id);
    context.insert("item_title", &item.title);
    context.insert(
        "revision",
        &revision_summary(&revision, &authors, item.current_revision_id),
    );
    context.insert("current_revision_id", &item.current_revision_id);
    context.insert("latest_state", &latest_state);
    context.insert("fields_html", &fields_html);
    context.insert("page_stylesheets", &page_stylesheets);
    if let Some(page_root) = &page_root {
        context.insert("page_root", page_root);
    }

    Ok(super::helpers::render_admin_template(
        &state,
        &viewer,
        "admin/revision-preview.html",
        context,
    )
    .await)
}

/// The two revisions a compare is asked for.
#[derive(Debug, Deserialize)]
struct CompareQuery {
    from: Uuid,
    to: Uuid,
}

/// Compare two revisions of an item, field by field.
///
/// Computed from the two filtered `fields` snapshots by
/// [`crate::content::revision_compare::compare_revisions`]; the older of the two
/// is always the left side, whichever order they were picked in.
async fn compare_revisions(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
    Query(query): Query<CompareQuery>,
) -> Response {
    let ItemRevisions { item, revisions } = match revisions_for_session(
        &state,
        &session,
        id,
        RevisionSelection::Ids(&[query.from, query.to]),
    )
    .await
    {
        Ok(loaded) => loaded,
        Err(refusal) => return refusal,
    };
    let [first, second] = revisions.as_slice() else {
        return super::helpers::render_not_found();
    };
    let (from, to) = if (second.created, second.id) < (first.created, first.id) {
        (second, first)
    } else {
        (first, second)
    };

    let content_type_fields = state
        .content_types()
        .get(&item.item_type)
        .map(|ct| ct.fields.clone())
        .unwrap_or_default();
    let comparison = crate::content::revision_compare::compare_revisions(
        &from.title,
        &from.fields,
        &to.title,
        &to.fields,
        &content_type_fields,
    );
    let authors = revision_authors(&state, &revisions).await;

    let mut context = tera::Context::new();
    context.insert("path", &format!("/item/{id}/revisions/compare"));
    context.insert("item_id", &id);
    context.insert("item_title", &item.title);
    context.insert(
        "from",
        &revision_summary(from, &authors, item.current_revision_id),
    );
    context.insert(
        "to",
        &revision_summary(to, &authors, item.current_revision_id),
    );
    context.insert("comparison", &comparison);

    super::helpers::render_admin_template(
        &state,
        &crate::routes::helpers::get_user_context(&session, &state).await,
        "admin/revision-compare.html",
        context,
    )
    .await
}

/// Check a submission of the revision form `form_id` from the session's
/// user: the form pipeline's token and saved state. `Err` is the response
/// that refuses it.
async fn check_revision_form(
    state: &AppState,
    session: &Session,
    user: &UserContext,
    posted: &PostedForm,
    form_id: &str,
) -> Result<crate::form::FormState, Response> {
    match super::admin_form::check_as(state, session, user, posted, form_id, Vec::new()).await {
        Ok(form_state) => Ok(form_state),
        Err(Ok(errors)) => Err(super::admin_form::refused(&errors)),
        Err(Err(response)) => Err(response),
    }
}

/// Tell plugins a revision form's submission was saved (`tap_form_submit`).
async fn revision_form_submitted(
    state: &AppState,
    user: &UserContext,
    form_state: &crate::form::FormState,
    posted: &PostedForm,
) {
    state
        .forms()
        .submitted(
            form_state,
            posted,
            None,
            &super::item_form::tap_state(state, user),
        )
        .await;
}

/// Revert to a previous revision, from the revision list's revert form.
async fn revert_revision(
    State(state): State<AppState>,
    session: Session,
    Path((id, rev_id)): Path<(Uuid, Uuid)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Result<Response, AppError> {
    let posted = PostedForm(pairs);
    let user = get_user_context(&session, &state).await;
    let form_state =
        match check_revision_form(&state, &session, &user, &posted, REVERT_FORM_ID).await {
            Ok(form_state) => form_state,
            Err(refusal) => return Ok(refusal),
        };

    match state.items().revert_to_revision(id, rev_id, &user).await {
        Ok(_) => {
            revision_form_submitted(&state, &user, &form_state, &posted).await;
            Ok(Redirect::to(&format!("/item/{id}/revisions")).into_response())
        }
        Err(e) => Err(write_error(e, "revert revision")),
    }
}

/// The gates deleting revision `rev_id` of item `id` passes, for the confirm
/// page and the delete alike: the revision read gates of
/// [`revisions_for_session`] (404, then 403), `delete revisions` with delete
/// access to the item (403), and never the current revision (409). On success
/// the item, the revision, and the session's user.
async fn revision_delete_gate(
    state: &AppState,
    session: &Session,
    id: Uuid,
    rev_id: Uuid,
) -> Result<(ItemRevisions, UserContext), Response> {
    let loaded =
        revisions_for_session(state, session, id, RevisionSelection::Ids(&[rev_id])).await?;
    if loaded.revisions.is_empty() {
        return Err(super::helpers::render_not_found());
    }
    let user = get_user_context(session, state).await;
    if !state
        .items()
        .may_delete_revisions(&loaded.item, &user)
        .await
        .unwrap_or(false)
    {
        return Err(super::helpers::render_forbidden(
            "You may not delete this item's revisions.",
        ));
    }
    if loaded.item.current_revision_id == Some(rev_id) {
        return Err(AppError::conflict("The current revision cannot be deleted.").into_response());
    }
    Ok((loaded, user))
}

/// Confirm deleting one past revision of an item.
///
/// `GET /item/{id}/revisions/{rev_id}/delete`: what the revision list's
/// Delete link opens, so the destructive POST is never one click away. The
/// same gates the POST checks are checked here too, and answer the same way,
/// so a user who cannot do it never sees a form offering to.
async fn confirm_delete_revision(
    State(state): State<AppState>,
    session: Session,
    Path((id, rev_id)): Path<(Uuid, Uuid)>,
) -> Response {
    let (ItemRevisions { item, revisions }, user) =
        match revision_delete_gate(&state, &session, id, rev_id).await {
            Ok(gated) => gated,
            Err(refusal) => return refusal,
        };
    let Some(revision) = revisions.first() else {
        return super::helpers::render_not_found();
    };
    let account = match super::helpers::require_login(&state, &session).await {
        Ok(account) => account,
        Err(refusal) => return refusal,
    };

    let authors = revision_authors(&state, &revisions).await;
    let summary = revision_summary(revision, &authors, item.current_revision_id);
    let path = format!("/item/{id}/revisions/{rev_id}/delete");
    // The buttons are markup in the pipeline form: its action is outside
    // `/admin`, so the form renders with the site's form templates, whose
    // submit button takes no danger style and prints its words untranslated.
    // The button names the revision by its date, translated here.
    let text = super::admin_nav::AdminText::for_page(&state, &user, &path).await;
    let date = summary["date"].as_str().unwrap_or_default().to_string();
    let buttons = format!(
        r#"<div class="form-actions"><button type="submit" class="button button--danger">{}</button> <a href="/item/{id}/revisions" class="button button--secondary">{}</a></div>"#,
        text.html("Delete the revision of {date}", &[("date", &date)]),
        text.html("Cancel", &[])
    );
    let form = crate::form::Form::new(REVISION_DELETE_FORM_ID)
        .action(path.clone())
        .attribute("novalidate", "novalidate")
        .element("actions", FormElement::markup(buttons).weight(10));
    let form_html = match super::admin_form::render(&state, &session, &account, form, &[]).await {
        Ok(html) => html,
        Err(response) => return response,
    };
    let mut context = tera::Context::new();
    context.insert("path", &path);
    context.insert("item_id", &id);
    context.insert("item_title", &item.title);
    context.insert("revision", &summary);
    context.insert("form", &form_html);

    super::helpers::render_admin_template(
        &state,
        &user,
        "admin/revision-delete-confirm.html",
        context,
    )
    .await
}

/// Delete one past revision of an item.
///
/// `POST /item/{id}/revisions/{rev_id}/delete`, from the confirm page's form.
/// The current revision is refused (409); a user who may view the item but
/// not delete its revisions gets 403, and one who may not view it 404, before
/// the form is checked, as the confirm page refuses them.
async fn delete_revision(
    State(state): State<AppState>,
    session: Session,
    Path((id, rev_id)): Path<(Uuid, Uuid)>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Result<Response, AppError> {
    let posted = PostedForm(pairs);
    let user = match revision_delete_gate(&state, &session, id, rev_id).await {
        Ok((_, user)) => user,
        Err(refusal) => return Ok(refusal),
    };
    let form_state = match check_revision_form(
        &state,
        &session,
        &user,
        &posted,
        REVISION_DELETE_FORM_ID,
    )
    .await
    {
        Ok(form_state) => form_state,
        Err(refusal) => return Ok(refusal),
    };

    match state.items().delete_revision(id, rev_id, &user).await {
        Ok(()) => {
            revision_form_submitted(&state, &user, &form_state, &posted).await;
            Ok(Redirect::to(&format!("/item/{id}/revisions")).into_response())
        }
        Err(RevisionDeleted::NotFound) => Err(AppError::not_found("Revision")),
        Err(RevisionDeleted::Forbidden) => Err(super::helpers::refusal_for(
            &user,
            "You may not delete this item's revisions.",
        )),
        Err(RevisionDeleted::Current) => Err(AppError::conflict(
            "The current revision cannot be deleted.",
        )),
        Err(RevisionDeleted::Failed(e)) => Err(AppError::internal_ctx(e, "delete revision")),
    }
}

/// List all content types (API endpoint).
async fn list_content_types(
    State(state): State<AppState>,
    Query(paging): Query<PageParams>,
) -> Json<Page<String>> {
    Json(Page::slice(
        state.content_types().type_names(),
        paging.window(100, 100),
    ))
}

/// List items by type (API endpoint).
async fn list_items_by_type(
    State(state): State<AppState>,
    session: Session,
    Path(item_type): Path<String>,
    Query(paging): Query<PageParams>,
) -> Result<Json<Page<ItemResponse>>, AppError> {
    let user = get_user_context(&session, &state).await;
    require_access_content(&user)?;
    // Published only, unless the caller is a site administrator, as
    // `list_items_api` and the MCP tools decide it; grouped items the caller
    // may not see are left out by the query itself (B298b).
    let group = state
        .items()
        .listing_group_predicate(&user, Some(std::slice::from_ref(&item_type)))
        .await;
    let items = state
        .items()
        .list_of_type(&item_type, group.as_ref())
        .await
        .map_err(|e| AppError::internal_ctx(e, "list items by type"))?;
    let items: Vec<_> = items
        .into_iter()
        .filter(|i| user.is_admin() || i.status >= 1)
        .collect();

    // Enforce item-level access via the seam (FR-8 Story 3.3). `ItemResponse`
    // omits fields, so this drops inaccessible items (field-filtering is moot).
    let count = items.len();
    let items = state
        .items()
        .filter_page_for_view(items, &user, "view", count)
        .await;

    Ok(Json(Page::slice(items, paging.window(20, 100)).map(|i| {
        ItemResponse {
            id: i.id,
            title: i.title,
            item_type: i.item_type,
            status: i.status,
        }
    })))
}

// =============================================================================
// JSON API Endpoints
// =============================================================================

/// Get a single item by ID (JSON API).
///
/// GET /api/v1/item/{id}?include=author
async fn get_item_api(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
    Query(query): Query<GetItemQuery>,
) -> Result<Json<ItemApiResponse>, AppError> {
    // Load item through the shared access-aware seam (FR-8 Story 3.3): enforces
    // item-level access (absent ⇒ 404) and drops fields this viewer may not see.
    let user = get_user_context(&session, &state).await;
    require_access_content(&user)?;
    let stage = super::helpers::viewer_stage(&state, &user, &session).await;
    let item = state
        .items()
        .load_for_view_filtered_in(id, &user, "view", stage)
        .await
        .map_err(|e| AppError::internal_ctx(e, "load item"))?
        .ok_or_else(|| AppError::not_found_id("item", id))?;

    // Check if we should include author
    let include_author = query
        .include
        .as_ref()
        .map(|s| s.split(',').any(|part| part.trim() == "author"))
        .unwrap_or(false);

    let author = if include_author {
        resolve_author(&state, item.author_id).await
    } else {
        None
    };

    Ok(Json(ItemApiResponse {
        id: item.id,
        item_type: item.item_type,
        title: item.title,
        status: item.status,
        author_id: item.author_id,
        author,
        created: item.created,
        changed: item.changed,
        promote: item.promote,
        sticky: item.sticky,
        fields: item.fields,
        stage_id: item.stage_id,
        item_group_id: item.item_group_id,
    }))
}

/// List items with filtering and pagination (JSON API).
///
/// GET /api/v1/items?type=article&status=1&page=1&per_page=20&include=author
async fn list_items_api(
    State(state): State<AppState>,
    session: Session,
    Query(query): Query<ListItemsQuery>,
    Query(paging): Query<PageParams>,
) -> Result<Json<Page<ItemApiResponse>>, AppError> {
    let window = paging.window(20, 100);
    let user = get_user_context(&session, &state).await;
    require_access_content(&user)?;
    // Published only, unless the caller is a site administrator: the rule the
    // MCP `list_items` tool applies. An unpublished item a caller may still
    // see (their own draft) is reached by its id.
    let status = if user.is_admin() {
        query.status
    } else {
        Some(query.status.unwrap_or(1).max(1))
    };

    // Check if we should include author
    let include_author = query
        .include
        .as_ref()
        .map(|s| s.split(',').any(|part| part.trim() == "author"))
        .unwrap_or(false);

    // Build query with filters. Group rules (B298b) are part of the query,
    // so the page and `total` leave out the grouped items this caller may
    // not see.
    let queried_types = query.item_type.clone().map(|t| vec![t]);
    let group = state
        .items()
        .listing_group_predicate(&user, queried_types.as_deref())
        .await;
    let (items, total) = state
        .items()
        .list_filtered(
            query.item_type.as_deref(),
            status,
            query.author_id,
            group.as_ref(),
            window.per_page,
            window.offset,
        )
        .await
        .map_err(|e| AppError::internal_ctx(e, "list items"))?;

    // Route the page through the shared access-aware seam (FR-8 Story 3.3):
    // drop items this viewer cannot see and fields they may not see. `total`
    // is the query's count: true for group rules, which the query applies,
    // and a superset only where a plugin's `tap_item_access` denies a row
    // (accurate access-aware totals for those are the gather over-fetch
    // layer's concern, Story 3.4).
    let page_len = items.len();
    let items = state
        .items()
        .filter_page_for_view(items, &user, "view", page_len)
        .await;

    // Optionally load authors
    let mut author_cache: std::collections::HashMap<Uuid, AuthorResponse> =
        std::collections::HashMap::new();
    if include_author {
        let author_ids: Vec<Uuid> = items.iter().map(|i| i.author_id).collect();
        for author_id in author_ids {
            if !author_cache.contains_key(&author_id)
                && let Ok(Some(user)) = state.users().find_by_id(author_id).await
            {
                author_cache.insert(
                    author_id,
                    AuthorResponse {
                        id: user.id,
                        name: user.shown_name().to_string(),
                    },
                );
            }
        }
    }

    let items_response: Vec<ItemApiResponse> = items
        .into_iter()
        .map(|item| {
            let author = if include_author {
                author_cache.get(&item.author_id).cloned()
            } else {
                None
            };
            ItemApiResponse {
                id: item.id,
                item_type: item.item_type,
                title: item.title,
                status: item.status,
                author_id: item.author_id,
                author,
                created: item.created,
                changed: item.changed,
                promote: item.promote,
                sticky: item.sticky,
                fields: item.fields,
                stage_id: item.stage_id,
                item_group_id: item.item_group_id,
            }
        })
        .collect();

    Ok(Json(Page::new(
        items_response,
        u64::try_from(total).unwrap_or(0),
        window,
    )))
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod api_gate_tests {
    use super::*;

    /// The JSON item reads take `access content`, as the MCP tools do: 401
    /// for an anonymous caller without it, 403 for a signed-in one, and the
    /// site administrator passes.
    #[test]
    fn item_reads_require_access_content() {
        let status = |user: &UserContext| {
            require_access_content(user)
                .err()
                .map(|e| e.into_response().status())
        };
        assert_eq!(
            status(&UserContext::anonymous()),
            Some(StatusCode::UNAUTHORIZED)
        );
        let id = Uuid::now_v7();
        assert_eq!(
            status(&UserContext::authenticated(id, vec![])),
            Some(StatusCode::FORBIDDEN)
        );
        assert_eq!(
            status(&UserContext::authenticated(
                id,
                vec!["access content".to_string()]
            )),
            None
        );
        assert_eq!(status(&UserContext::administrator(id, vec![])), None);
    }

    /// The title limit is the MCP tools' limit.
    #[test]
    fn titles_are_capped_as_mcp_caps_them() {
        let limit = crate::content::MAX_TITLE_LENGTH;
        assert_eq!(limit, 1000);
        assert!(check_title_length(&"t".repeat(limit)).is_ok());
        assert_eq!(
            check_title_length(&"t".repeat(limit + 1))
                .unwrap_err()
                .into_response()
                .status(),
            StatusCode::BAD_REQUEST
        );
    }
}

#[cfg(test)]
mod tests {
    use super::{
        PageFiles, human_size, referenced_item_entry, render_file_field, render_file_value,
        render_telephone_value,
    };
    use serde_json::json;
    use uuid::Uuid;

    fn media(title: &str, fields: serde_json::Value) -> crate::models::Item {
        crate::models::Item {
            id: Uuid::nil(),
            current_revision_id: None,
            item_type: "media".to_string(),
            title: title.to_string(),
            author_id: Uuid::nil(),
            status: 1,
            created: 0,
            changed: 0,
            promote: 0,
            sticky: 0,
            fields,
            stage_id: Uuid::nil(),
            language: "en".to_string(),
            item_group_id: Uuid::nil(),
            retention_days: None,
            comment_mode: None,
        }
    }

    fn media_fields() -> Vec<trovato_sdk::types::FieldDefinition> {
        vec![trovato_sdk::types::FieldDefinition::new(
            "field_file",
            trovato_sdk::types::FieldType::File,
        )]
    }

    fn file(id: Uuid, mime: &str, alt: Option<&str>) -> serde_json::Value {
        json!({"id": id, "url": "/files/a.png", "path": "a.png", "mime": mime, "alt": alt})
    }

    #[test]
    fn a_referenced_image_takes_the_media_alt_then_the_file_alt_then_the_title() {
        let id = Uuid::now_v7();
        let files: PageFiles = [(id, file(id, "image/png", Some("File alt")))].into();
        let value = json!({"field_file": id.to_string(), "field_alt_text": "Media alt"});
        let entry = referenced_item_entry(&media("Title", value), &media_fields(), &files);
        assert_eq!(entry["image"]["alt"], "Media alt");
        assert_eq!(entry["files"][0]["alt"], "Media alt");
        assert_eq!(entry["url"], format!("/item/{}", Uuid::nil()));

        let value = json!({"field_file": id.to_string(), "field_alt_text": " "});
        let entry = referenced_item_entry(&media("Title", value), &media_fields(), &files);
        assert_eq!(entry["image"]["alt"], "File alt");

        let files: PageFiles = [(id, file(id, "image/png", None))].into();
        let value = json!({"field_file": id.to_string()});
        let entry = referenced_item_entry(&media("Title", value), &media_fields(), &files);
        assert_eq!(entry["image"]["alt"], "Title");
    }

    #[test]
    fn a_file_the_viewer_may_not_be_served_is_not_in_the_entry() {
        // `files` holds only what the viewer may be served: a file missing
        // from it is in neither `files` nor `image`.
        let served = Uuid::now_v7();
        let refused = Uuid::now_v7();
        let files: PageFiles = [(served, file(served, "application/pdf", None))].into();
        let value = json!({"field_file": [refused.to_string(), served.to_string()]});
        let entry = referenced_item_entry(&media("Title", value), &media_fields(), &files);
        assert_eq!(entry["files"].as_array().map(Vec::len), Some(1));
        assert_eq!(entry["files"][0]["id"], json!(served));
        assert!(entry["image"].is_null(), "a PDF is no image");
        assert!(!entry.to_string().contains(&refused.to_string()));
    }

    #[test]
    fn a_telephone_dials_its_e164_form_when_it_has_one() {
        assert_eq!(
            render_telephone_value(&json!({"value": "+39 0583 123456", "e164": "+390583123456"}))
                .as_deref(),
            Some("<a href=\"tel:+390583123456\">+39 0583 123456</a>")
        );
    }

    #[test]
    fn a_national_telephone_dials_its_digits_without_a_country_prefix() {
        assert_eq!(
            render_telephone_value(&json!({"value": "0583 123456"})).as_deref(),
            Some("<a href=\"tel:0583123456\">0583 123456</a>")
        );
    }

    #[test]
    fn an_image_file_is_an_img_with_its_alt_text_escaped() {
        let file = json!({
            "url": "/files/2026/12/a_<x>.png",
            "filename": "a.png",
            "mime": "image/png",
            "size": 10,
            "alt": "A \"quoted\" <stage>",
        });
        assert_eq!(
            render_file_value(&file, "Title").as_deref(),
            Some(
                "<img src=\"/files/2026/12/a_&lt;x&gt;.png\" alt=\"A &quot;quoted&quot; &lt;stage&gt;\" loading=\"lazy\">"
            )
        );
    }

    #[test]
    fn an_image_with_no_alt_text_takes_the_item_title() {
        for alt in [json!(null), json!("  ")] {
            let file = json!({"url": "/files/a.png", "filename": "a.png", "mime": "image/png", "alt": alt});
            assert_eq!(
                render_file_value(&file, "Tom & Jerry").as_deref(),
                Some("<img src=\"/files/a.png\" alt=\"Tom &amp; Jerry\" loading=\"lazy\">")
            );
        }
    }

    #[test]
    fn any_other_file_is_a_link_named_by_its_filename_with_its_size() {
        let file = json!({
            "url": "/files/p.pdf",
            "filename": "R&D <plan>.pdf",
            "mime": "application/pdf",
            "size": 2_621_440,
        });
        assert_eq!(
            render_file_value(&file, "Title").as_deref(),
            Some(
                "<a href=\"/files/p.pdf\" type=\"application/pdf\">R&amp;D &lt;plan&gt;.pdf</a> <span class=\"field__file-size\">(2.5 MB)</span>"
            )
        );
    }

    #[test]
    fn sizes_read_as_a_person_says_them() {
        assert_eq!(human_size(0), "0 B");
        assert_eq!(human_size(1023), "1023 B");
        assert_eq!(human_size(1024), "1.0 KB");
        assert_eq!(human_size(4300), "4.2 KB");
        assert_eq!(human_size(5 * 1024 * 1024 * 1024), "5.0 GB");
        assert_eq!(human_size(3 * 1024 * 1024 * 1024 * 1024), "3072.0 GB");
    }

    #[test]
    fn a_file_named_twice_renders_twice_in_the_fields_order() {
        let a = uuid::Uuid::now_v7();
        let b = uuid::Uuid::now_v7();
        let missing = uuid::Uuid::now_v7();
        let defs = vec![
            trovato_sdk::types::FieldDefinition::new(
                "field_docs",
                trovato_sdk::types::FieldType::File,
            )
            .label("Docs"),
        ];
        let files: super::PageFiles = [
            (a, json!({"url": "/files/a.pdf", "filename": "a.pdf", "mime": "application/pdf", "size": 1})),
            (b, json!({"url": "/files/b.pdf", "filename": "b.pdf", "mime": "application/pdf", "size": 1})),
        ]
        .into_iter()
        .collect();
        let value = json!([
            a.to_string(),
            b.to_string(),
            missing.to_string(),
            a.to_string()
        ]);
        let html = render_file_field("field_docs", &defs, &value, &files, "Title");
        let order: Vec<&str> = html
            .match_indices("href=\"")
            .map(|(i, _)| &html[i + 6..i + 18])
            .collect();
        assert_eq!(
            order,
            vec!["/files/a.pdf", "/files/b.pdf", "/files/a.pdf"],
            "{html}"
        );
        assert!(!html.contains(&missing.to_string()), "{html}");
    }
}
