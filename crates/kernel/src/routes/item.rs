//! Item CRUD route handlers.
//!
//! Provides endpoints for viewing, creating, editing, and deleting content items.

use crate::routes::routing::{Erase as _, get, post};
use axum::{
    Extension, Form, Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{Html, IntoResponse, Redirect, Response},
};
use serde::{Deserialize, Serialize};
use tower_sessions::Session;
use uuid::Uuid;

use crate::content::submission::PostedForm;
use crate::content::translation_history::told_together;
use crate::content::{FieldMode, ItemRevisions, RevisionAccess, RevisionSelection};
use crate::error::AppError;
use crate::form::FormElement;
use crate::middleware::language::ResolvedLanguage;
use crate::models::stage::LIVE_STAGE_ID;
use crate::models::{Item, UrlAlias};
use crate::pagination::{Page, PageParams};
use crate::state::AppState;
use crate::tap::UserContext;

use super::helpers::{PageId, html_escape};
use super::item_media::ItemPost;

/// The revision list's one revert form. Each row's Revert button joins it
/// through its `form` attribute and posts to its own revision's address with
/// `formaction`, so the list builds one form however long the history is.
pub(super) const REVERT_FORM_ID: &str = "revision_revert_form";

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
    /// Without [`Self::after`] it is an older address, and redirects to the
    /// page's cursor.
    pub page: Option<String>,
    /// The cursor the page of the comment thread starts at
    /// (`ThreadCursor::from_param`); anything else is the first page.
    pub after: Option<String>,
    /// The stage to read the item in, by id, in place of the session's: a
    /// link that says which version it shows (Live's id for Live). Asked of
    /// [`super::helpers::read_stages`] as the session's stage is, so without
    /// `use stages`, or for a stage that is not there, it is Live.
    pub stage: Option<String>,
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
    /// `None` and carries [`field@Self::posted`] instead.
    pub fields: Option<serde_json::Value>,
    /// Every pair of a form body and the files sent with it, for the forms
    /// pipeline; `None` on JSON.
    pub posted: Option<ItemPost>,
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
    /// Every pair of a form body; `None` on JSON.
    fn posted(&self) -> Option<&crate::content::submission::PostedForm> {
        self.posted.as_ref().map(|post| &post.form)
    }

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

    /// Build a submission from a decoded form body.
    fn from_form(post: ItemPost) -> Self {
        let form = &post.form;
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
            comment_mode: super::item_form::requested_comment_mode(form),
            retention_days: form
                .contains(super::item_form::RETENTION_RENDERED)
                .then(|| get(super::item_form::RETENTION_FIELD).unwrap_or_default()),
            posted: Some(post),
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

impl axum::extract::FromRequest<AppState> for ItemSubmission {
    type Rejection = AppError;

    async fn from_request(
        req: axum::extract::Request,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let content_type = req
            .headers()
            .get(axum::http::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();

        if content_type.starts_with("application/x-www-form-urlencoded")
            || super::item_media::is_multipart(&req)
        {
            return Ok(Self::from_form(ItemPost::from_request(req, state).await?));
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
pub(crate) fn write_error(e: anyhow::Error, context: &'static str) -> AppError {
    if let Some(denied) = e.downcast_ref::<crate::content::WriteDenied>() {
        return AppError::forbidden(denied.to_string());
    }
    if let Some(invalid) = e.downcast_ref::<crate::content::PageBuilderInvalid>() {
        return page_builder_invalid(invalid);
    }
    // A comment's value nobody can say who is shown, while a guard of fields fails.
    if let Some(refused @ crate::content::comment_kind::CommentRefused::Unavailable) =
        e.downcast_ref::<crate::content::comment_kind::CommentRefused>()
    {
        return AppError::with_status(StatusCode::SERVICE_UNAVAILABLE, refused.to_string());
    }
    // An item that is not content saved in a stage, or moved to one: the
    // client's to fix.
    if let Some(refused) = e.downcast_ref::<crate::content::kind::LiveOnly>() {
        return AppError::conflict(refused.to_string());
    }
    if let Some(refused) = e.downcast_ref::<crate::content::menu_link_kind::MenuLinkRefused>() {
        return match refused {
            crate::content::menu_link_kind::MenuLinkRefused::Denied => {
                AppError::forbidden(refused.to_string())
            }
            _ => AppError::conflict(refused.to_string()),
        };
    }
    if let Some(refused) = e.downcast_ref::<crate::content::profile_kind::ProfileRefused>() {
        return AppError::conflict(refused.to_string());
    }
    if let Some(held) = e.downcast_ref::<crate::content::profile_kind::AccountHeld>() {
        return AppError::conflict(held.to_string());
    }
    // A value the one field check refused (a constraint, cardinality, a tag
    // outside the field's category) is the client's to fix: 422, naming each
    // one with its own code.
    if let Some(invalid) = e.downcast_ref::<crate::content::InvalidFieldValues>() {
        return AppError::validation(
            invalid
                .0
                .iter()
                .map(|v| {
                    AppError::field_error(
                        v.path.clone().unwrap_or_else(|| v.field.clone()),
                        v.code,
                        v.message.clone(),
                    )
                })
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
        .route("/item/{id}/delete", get(delete_item_page).post(delete_item.erased()))
        // Revision history
        .route("/item/{id}/revisions", get(list_revisions))
        .route("/item/{id}/revisions/compare", get(compare_revisions))
        .route("/item/{id}/latest", get(latest_version))
        .route("/item/{id}/revisions/{rev_id}", get(preview_revision))
        .route("/item/{id}/revert/{rev_id}", post(revert_revision))
        .route(
            "/item/{id}/revisions/{rev_id}/delete",
            get(confirm_delete_revision).post(delete_revision.erased()),
        )
}

/// The item JSON API, under `/api/v1` ([`super::api`]).
pub fn api() -> super::api::ApiRoutes {
    use super::api::doc;
    super::api::ApiRoutes::new("content")
        .get(
            "/content-types",
            list_content_types,
            doc("List content type machine names").paged(100, 100),
        )
        .get(
            "/items",
            list_items_api,
            doc("List content items with filters and pagination")
                .query("type", "Content type filter")
                .query("status", "Status filter: 1 published, 0 unpublished")
                .query("author_id", "Author UUID filter")
                .query("include", "`author` to embed each item's author")
                .paged(20, 100),
        )
        .get(
            "/items/{type}",
            list_items_by_type,
            doc("List the items of one content type").paged(20, 100),
        )
        .get(
            "/item/{id}",
            get_item_api,
            doc("Get a single content item by ID")
                .query("include", "`author` to embed the item's author"),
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
    item: Option<&Item>,
) -> std::collections::HashMap<String, FieldMode> {
    let creating = item.is_none();
    let names: Vec<String> = content_type
        .fields
        .iter()
        .map(|f| f.field_name.clone())
        .collect();
    // The item's own group context decides both, so the form shows what the
    // viewer's roles in the item's groups allow; a new item has none yet.
    let (may_view, may_edit) = match item {
        Some(item) => state.items().field_access_to_edit(user, item, &names).await,
        None => (
            state
                .items()
                .field_access_decisions(user, item_type, &names, "view")
                .await,
            state
                .items()
                .field_access_decisions(user, item_type, &names, "edit")
                .await,
        ),
    };
    names
        .into_iter()
        .map(|name| {
            let mode = FieldMode::from_decisions(
                may_view.get(&name).copied().unwrap_or(false),
                may_edit.get(&name).copied().unwrap_or(false),
                creating,
            );
            (name, mode)
        })
        .collect()
}

/// Which address of `/item/{id}` was asked for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ItemAddress {
    /// The page.
    Page,
    /// The JSON resource under `/api/v1`.
    Json,
}

/// Where an item that is not content is shown, when it has an address of its
/// own there and `viewer` may see both the item and that address: a comment's
/// permalink, a tag's page, a profile's account. A comment alone has a JSON
/// resource of its own, which its JSON address answers with. `None` is a 404
/// for every other case, so the answer never tells a kept item from none.
async fn own_address(
    state: &AppState,
    viewer: &UserContext,
    item: &Item,
    asked: ItemAddress,
) -> Option<String> {
    use crate::content::kind;
    let kind = kind::name_of(state.db(), item.kind).await.ok().flatten()?;
    if !matches!(
        &*kind,
        kind::COMMENT_KIND | kind::TAG_KIND | kind::PROFILE_KIND
    ) || !state
        .items()
        .check_access(item, "view", viewer)
        .await
        .unwrap_or(false)
    {
        return None;
    }
    let prefix = crate::i18n::request_language_prefix();
    match (&*kind, asked) {
        (kind::COMMENT_KIND, _) => {
            if !super::comment::opens_for(state, viewer, item.id).await {
                return None;
            }
            Some(match asked {
                ItemAddress::Page => format!("{prefix}/comment/{}", item.id),
                ItemAddress::Json => format!("/api/v1/comment/{}", item.id),
            })
        }
        (kind::TAG_KIND, _) => {
            let language =
                crate::i18n::request_language().unwrap_or_else(|| state.default_language());
            match state.gather().term_page(item.id, &language).await {
                // An alias written straight to the table may name another
                // host; the site is not left for it.
                Ok(Some(page)) => Some(page)
                    .filter(|page| super::helpers::is_local_path(page))
                    .map(|page| format!("{prefix}{page}")),
                // A tag with no page of its own is shown on its category's
                // page, for a viewer who may open it (BG11 part 13).
                Ok(None) if asked == ItemAddress::Page => {
                    super::admin_taxonomy::category_page(state, viewer, item.id)
                        .await
                        .map(|page| format!("{prefix}{page}"))
                }
                Ok(None) => None,
                Err(e) => {
                    tracing::warn!(item_id = %item.id, error = %e, "a tag's page could not be read");
                    None
                }
            }
        }
        // A profile item is its account's: they share the author.
        (kind::PROFILE_KIND, _) => super::user_profile::opens_for(state, viewer, item.author_id)
            .await
            .then(|| format!("{prefix}/user/{}", item.author_id)),
        _ => None,
    }
}

/// Where the page of translation `id` is, for a `viewer` who may see it: its
/// original's, in its language. `None` for anything else, a translation too that
/// they may not see, whose original is no content and so has no page here, or
/// whose language the site does not have now.
async fn translation_address(state: &AppState, viewer: &UserContext, id: Uuid) -> Option<String> {
    let shown = state.items().translation_shown_at(id, viewer).await;
    let (original, language) = shown
        .inspect_err(
            |e| tracing::warn!(item_id = %id, error = %e, "a translation could not be read"),
        )
        .ok()??;
    if original.kind != crate::content::kind::CONTENT_CODE
        || original.stage_id != LIVE_STAGE_ID
        || !state.known_languages().contains(&language)
    {
        return None;
    }
    Some(super::helpers::item_path_in(state, original.id, &language).await)
}

/// A permanent redirect to `address`.
fn moved_to(address: String) -> Response {
    (
        StatusCode::MOVED_PERMANENTLY,
        [(axum::http::header::LOCATION, address)],
    )
        .into_response()
}

/// View an item.
///
/// `/item/{id}` is content's address. An item of another kind answers 404, or
/// redirects to its own address when it has one the viewer may open
/// ([`own_address`], [`translation_address`]).
async fn view_item(
    State(state): State<AppState>,
    Extension(lang): Extension<ResolvedLanguage>,
    requested: Option<Extension<crate::middleware::RequestedPath>>,
    session: Session,
    PageId(id): PageId<Uuid>,
    Query(query): Query<ViewItemQuery>,
    axum::extract::RawQuery(raw_query): axum::extract::RawQuery,
) -> Result<Response, AppError> {
    item_page(state, lang, requested, session, id, query, raw_query, None).await
}

/// The page of the item `id` again, for the visitor of `session`, with the live
/// block form they sent from it that failed its checks: the page as they see it
/// now, or the answer it gives one who may not.
pub(super) async fn page_again(
    state: &AppState,
    session: &Session,
    lang: ResolvedLanguage,
    id: Uuid,
    path: String,
    raw_query: Option<String>,
    failed: &super::live_blocks::FailedBlock<'_>,
) -> Response {
    let query = format!("/?{}", raw_query.as_deref().unwrap_or_default())
        .parse::<axum::http::Uri>()
        .ok()
        .and_then(|uri| Query::<ViewItemQuery>::try_from_uri(&uri).ok())
        .map(|Query(query)| query)
        .unwrap_or_default();
    item_page(
        state.clone(),
        lang,
        Some(Extension(crate::middleware::RequestedPath(path))),
        session.clone(),
        id,
        query,
        raw_query,
        Some(failed),
    )
    .await
    .unwrap_or_else(IntoResponse::into_response)
}

/// [`view_item`], and [`page_again`] with `failed`.
#[allow(clippy::too_many_arguments)] // The request's parts, as the handler gets them.
async fn item_page(
    state: AppState,
    lang: ResolvedLanguage,
    requested: Option<Extension<crate::middleware::RequestedPath>>,
    session: Session,
    id: Uuid,
    query: ViewItemQuery,
    raw_query: Option<String>,
    failed: Option<&super::live_blocks::FailedBlock<'_>>,
) -> Result<Response, AppError> {
    let user = get_user_context(&session, &state).await;
    // The stage the link names, else the session's, for a holder of `use
    // stages`: its pending revision of the item is what the page shows
    // (B441). A link naming Live (or a value that is no stage id) is Live.
    let stage = match query.stage.as_deref() {
        Some(asked) => super::helpers::read_stages(&state, &user, asked.trim().parse().ok())
            .await
            .into_iter()
            .find(|s| *s != LIVE_STAGE_ID),
        None => super::helpers::viewer_stage(&state, &user, &session).await,
    };

    // Load the item, then its view tap. One of another kind goes no further
    // than its own address, so no plugin hears of a view that is not there.
    let viewed = match state.items().load_to_view(id, stage).await {
        Ok(Some(item)) if item.kind != crate::content::kind::CONTENT_CODE => {
            return match own_address(&state, &user, &item, ItemAddress::Page).await {
                Some(address) => Ok(moved_to(address)),
                None => Err(AppError::with_status(
                    StatusCode::NOT_FOUND,
                    "Item not found",
                )),
            };
        }
        Ok(Some(item)) => Box::pin(state.items().view_loaded(item, &user)).await,
        // In a box: a rare answer that would otherwise take room on the stack
        // of every page.
        Ok(None) => match Box::pin(translation_address(&state, &user, id)).await {
            Some(address) => return Ok(moved_to(address)),
            None => Ok(None),
        },
        Err(e) => Err(e),
    };
    let (mut item, render_outputs) = match viewed {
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

    // A type with no standalone page answers 404 here too (B306), exactly as
    // a missing item does, so an alias to it also 404s. An administrator
    // sees the page anyway, with a warning: `has_page` is a visibility
    // setting for visitors, not a lock against the people who manage content.
    let no_standalone_page = !state.content_types().has_page(&item.item_type);
    if no_standalone_page && !user.can(crate::content::ADMINISTER_CONTENT) {
        return Err(AppError::with_status(
            StatusCode::NOT_FOUND,
            "Item not found",
        ));
    }

    // An address of before a thread's pages had cursors: `?page=N` alone.
    let thread_place = super::comment::ThreadPlace {
        after: query.after.as_deref(),
        page: query.page.as_deref().and_then(|p| p.trim().parse().ok()),
    };
    if thread_place.after.is_none() && thread_place.page.is_some() {
        // The address as asked, so an alias stays one. One that starts with
        // two slashes would name another host.
        let own = format!("/item/{id}");
        let asked = requested
            .as_ref()
            .map(|Extension(crate::middleware::RequestedPath(path))| path.as_str())
            .filter(|path| path.starts_with('/') && !path.starts_with("//"))
            .unwrap_or(&own);
        let query = raw_query.as_deref().unwrap_or_default();
        if let Some(address) =
            super::comment::numbered_page(&state, &item, asked, thread_place, query).await
        {
            return Ok(moved_to(address));
        }
    }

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
                .accessible_fields_of(&user, &item, &names, "view")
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

    // A link to an item becomes one to the address it has now, or goes when the
    // viewer may not see it: the templates read `item.fields` too.
    if let Some(settled) = crate::display::link_targets::settled(
        &state,
        &user,
        &item.fields,
        &content_type_fields,
        &active_language,
    )
    .await
    {
        item.fields = settled;
    }

    // Resolve the File and RecordReference fields once: the referenced items
    // this viewer may view, and every file of the page and of those items the
    // viewer may fetch, under the rule `/files/{path}` applies, in a fixed
    // number of statements. The rendered fields, `referenced_files` and
    // `referenced_items` all read it.
    // Its media likewise, read once from the stage the page reads.
    let page = Box::pin(resolve_page(
        &state,
        &user,
        Some(item.id),
        &item.fields,
        &content_type_fields,
        stage.as_slice(),
        &active_language,
    ))
    .await;

    let own_path = format!("/item/{id}");
    let live_page = super::live_blocks::LivePage {
        session: &session,
        shown: super::live_blocks::Shown::Item(id),
        path: requested.as_ref().map_or(
            &own_path,
            |Extension(crate::middleware::RequestedPath(path))| path,
        ),
        query: raw_query.as_deref(),
        stage,
        failed,
    };

    // Render fields through filter pipeline. Boxed, as the files above: each is
    // a large future, which held in this one takes its size from every page.
    // The item's fields through the display plan and the `full` lens.
    let crate::display::load::Rendered {
        tree: display,
        stylesheets: page_stylesheets,
        scripts: page_scripts,
        page_root,
    } = Box::pin(crate::display::load::render(
        &state,
        &user,
        crate::display::load::Request {
            id: Some(item.id),
            item_type: &item.item_type,
            title: &item.title,
            fields: &item.fields,
            definitions: &content_type_fields,
            lens: crate::display::lens::FULL,
            language: &active_language,
            stage: Some(item.stage_id),
            created: Some(item.created),
            changed: Some(item.changed),
            live: super::live_blocks::LiveMode::Page(&live_page),
        },
        &page,
    ))
    .await;
    let mut children_html = display.lens.html();

    // Every plugin's `tap_item_view` output, collected once. It reaches the
    // template on its own as `plugin_output`, for a theme that lays out its own
    // fields, and is still appended to `children` exactly as before.
    // A render tree (`#type`) is drawn by the theme, not shown as JSON; a
    // string of HTML is cleaned (`display::plugin_output`) before any
    // template sees it.
    let plugin_output: String = render_outputs
        .iter()
        .map(|output| state.theme().render_view_output(output))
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
    // What names this item is a field of the referring one: none while every
    // field is hidden.
    let types = if state.items().hides_every_field(&user) {
        Vec::new()
    } else {
        state.content_types().list_all().await
    };
    for ct in types {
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
    // `lens/full--<type>--<id>`, `lens/full--<type>`, `lens/full`, a theme's
    // `elements/item*` override first at each level.
    let suggestions = crate::display::item_template_suggestions(&item.item_type, item.id);
    let suggestion_refs: Vec<&str> = suggestions.iter().map(|s| s.as_str()).collect();
    let template = state
        .theme()
        .resolve_template(&suggestion_refs)
        .unwrap_or_else(|| "lens/full.html".to_string());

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
    // The planned display tree the `lens/full*` templates walk.
    context.insert("display", &display);
    super::helpers::merge_page_assets(
        state.theme(),
        &mut context,
        &page_stylesheets,
        &crate::display::behaviour::scripts(&display.behaviours),
        state.runtime().map_tiles.as_ref(),
    );
    // The stylesheets the item's plugin looks and layout declare.
    super::helpers::merge_page_assets(
        state.theme(),
        &mut context,
        &display.stylesheets.iter().cloned().collect::<Vec<_>>(),
        &[],
        state.runtime().map_tiles.as_ref(),
    );
    // What the page builder's gather references draw needs, after the
    // item's own behaviours.
    super::helpers::merge_page_assets(
        state.theme(),
        &mut context,
        &[],
        &page_scripts,
        state.runtime().map_tiles.as_ref(),
    );
    // The page's root values (declared defaults when it has no page builder
    // content), for the item and page templates and every tile on the page.
    context.insert(
        "page_root",
        &page_root.unwrap_or_else(|| {
            crate::content::page_builder::page_root_defaults(state.theme().components())
        }),
    );
    context.insert("plugin_output", &plugin_output);
    // The log cells, for a theme that lays them out under the title.
    context.insert(
        "log",
        &crate::display::log::Log::of(&item.fields, Some(item.created), None),
    );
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
    if no_standalone_page {
        context.insert(
            "messages",
            &[serde_json::json!({
                "type": "warning",
                "text": "Items of this type have no standalone page. A visitor gets \"Page not found\" here; you see it because you administer content.",
            })],
        );
    }

    let item_html = state
        .theme()
        .tera()
        .render(&template, &context)
        .unwrap_or_else(|_| {
            // Fallback if template rendering fails
            format!("<h1>{}</h1>{}", html_escape(&item.title), children_html)
        });
    // Every `h2` and `h3` of the rendered item gets an anchor, and an "On
    // this page" tile lists them; `settle` checks them against the finished page.
    let (item_html, headings) = crate::content::headings::anchor_headings(&item_html);
    context.insert("page_headings", &headings);

    // Wrap in page layout with site context.
    //
    // `requested_path` goes in first: this route is the common case for reaching
    // a page through an alias, so `current_path` here is `/item/{uuid}` and the
    // address the visitor typed is the only thing a menu can be matched against.
    let item_path = format!("/item/{id}");
    if let Some(Extension(crate::middleware::RequestedPath(ref requested_path))) = requested {
        context.insert("requested_path", requested_path);
    }
    // A link naming its stage (`?stage=`) shows that stage, whatever the
    // session works in: the preview banner says the stage this page shows
    // (Live: none), not the session's.
    if query.stage.is_some() {
        context.insert(
            super::stage_ui::PAGE_STAGE_KEY,
            &stage.unwrap_or(LIVE_STAGE_ID).to_string(),
        );
    }

    // The edit bar (B657), for a signed in viewer who may edit or translate
    // the item. Nobody else's page carries, or pays for, anything.
    if user.authenticated {
        // A link naming its stage shows that stage; the edit form opens the
        // session's.
        let working_stage = if query.stage.is_some() {
            super::helpers::viewer_stage(&state, &user, &session).await
        } else {
            stage
        };
        let tasks = super::item_tasks::item_tasks(
            &state,
            &user,
            super::item_tasks::ItemPage {
                id,
                stage,
                working_stage,
                language: &active_language,
                path: context
                    .get("requested_path")
                    .and_then(|v| v.as_str())
                    .unwrap_or(&item_path),
                query: raw_query.as_deref(),
            },
        )
        .await;
        if !tasks.is_empty() {
            context.insert(super::item_tasks::ITEM_TASKS_KEY, &tasks);
        }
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

    Box::pin(super::helpers::inject_site_context_for(
        &state,
        &session,
        &user,
        &mut context,
        &item_path,
    ))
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
    let comments = Box::pin(super::comment::render_thread(
        &state,
        &session,
        &item,
        &user,
        &canonical_path,
        query.comment.as_deref(),
        thread_place,
    ))
    .await;
    super::helpers::merge_page_assets(
        state.theme(),
        &mut context,
        &comments.stylesheets,
        &comments.scripts,
        state.runtime().map_tiles.as_ref(),
    );
    let item_html = format!("{item_html}{}", comments.html);

    let page_html = state
        .theme()
        .render_page(&item_path, &item.title, &item_html, &mut context)
        .map_err(|e| AppError::internal_ctx(e, "render item page"))?;

    Ok(Html(crate::content::headings::settle(page_html, &headings)).into_response())
}

/// Render an item's fields as its page shows them, through the display plan
/// and the `full` lens ([`crate::display::load::render`]): the fields in the
/// lens's order (the type's field order unless a lens configuration says
/// otherwise), each through its look, after resolving what its File and
/// RecordReference fields point at for `viewer` ([`resolve_page`]).
///
/// The revision pages and the form preview draw through this, so a past
/// revision or an unsaved edit is shown exactly as the item page would show
/// it. The caller hands in fields already cut to what the viewer may see.
pub(crate) async fn render_item_fields(
    state: &AppState,
    viewer: &UserContext,
    request: crate::display::load::Request<'_>,
) -> crate::display::load::Rendered {
    let page = resolve_page(
        state,
        viewer,
        request.id,
        request.fields,
        request.definitions,
        request.stage.as_slice(),
        request.language,
    )
    .await;
    crate::display::load::render(state, viewer, request, &page).await
}

/// Every file a page's File fields name that its viewer may be served, keyed
/// by file id, each `{id, url, filename, mime, size, alt}`
/// ([`crate::content::ItemService::servable_files_by_id`]).
pub(crate) type PageFiles = std::collections::HashMap<Uuid, serde_json::Value>;

/// The items a page's `RecordReference` fields point at, as the template
/// reads them (`referenced_items`): keyed by field name, one entry per stored
/// value the viewer may view, in the field's order, each
/// `{id, title, type, url, files, image, caption, credit}`. `files` are the referenced item's
/// own File field values the viewer may be served, each a [`PageFiles`] entry
/// whose `alt` is the referenced item's `field_alt_text`, else the alt text of the
/// file's media item, else the referenced item's title; `image` is the first of them that
/// is an `image/*` file, or null; `caption` is the item's `field_caption` through
/// its text format (filtered HTML) and `credit` its `field_credit` (plain
/// text), each null when empty. A field with no viewable target is left out.
pub(crate) type ReferencedItems = std::collections::HashMap<String, Vec<serde_json::Value>>;

/// What a page shows of the files and items its fields point at, resolved
/// once ([`resolve_page`]): the rendered fields and the template both read it.
#[derive(Debug, Default)]
pub(crate) struct PageResolution {
    /// Every file the page may show the viewer: its own File fields' files
    /// and its referenced items' files; and every media item its Media fields
    /// and theirs name that the viewer may see, by the media item's id
    /// ([`crate::content::ItemService::media_for_rows`]).
    pub files: PageFiles,
    /// The `referenced_items` the template reads.
    pub references: ReferencedItems,
    /// What the page's one read of its media looked for.
    pub media: crate::content::media_load::PageMedia,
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
///   for the page's own fields;
/// - the media items of the page's Media fields and of those items' resolve
///   together in one statement ([`crate::content::ItemService::media_for_rows`]).
///
/// `id` is the page's own item, `None` when it is not saved; `stages` the stages
/// the page reads its media from, none for Live alone; `language` the one it is
/// drawn in, whose translations of the files' and media's texts it shows.
///
/// No query is made when no such field has a value. A failed lookup is
/// logged and resolves nothing, so the page renders without it rather than
/// failing.
pub(crate) async fn resolve_page(
    state: &AppState,
    viewer: &UserContext,
    id: Option<Uuid>,
    fields: &serde_json::Value,
    content_type_fields: &[trovato_sdk::types::FieldDefinition],
    stages: &[Uuid],
    language: &str,
) -> PageResolution {
    let words = super::gather::query_language(state, language);
    // The stored ids of each RecordReference field, in field order.
    let reference_fields: Vec<(String, Vec<Uuid>)> = content_type_fields
        .iter()
        .filter(|d| {
            // A reference to a category term names a row of `category_tag`,
            // never an item: asking the item cache and then the database for
            // it finds nothing, so it missed on every view and cost a
            // statement each time. The page shows terms through its category
            // fields, not here.
            matches!(
                &d.field_type,
                trovato_sdk::types::FieldType::RecordReference(target)
                    if target != crate::content::CATEGORY_TERM_RECORD_TYPE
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
    let mut files = if file_ids.is_empty() {
        PageFiles::new()
    } else {
        let storage = state.files().storage();
        state
            .items()
            .servable_files_by_id(
                &file_ids,
                |uri| storage.public_url(uri),
                viewer,
                words.as_deref(),
            )
            .await
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, "failed to resolve file fields");
                PageFiles::new()
            })
    };

    // One more for every media item they name.
    let mut media_ids: Vec<Uuid> =
        crate::content::media_field::ids_in(fields, content_type_fields).collect();
    for item in referenced.values() {
        media_ids.extend(crate::content::media_field::ids_in(
            &item.fields,
            &definitions[&item.item_type],
        ));
    }
    let shown_on: Vec<Uuid> = id.into_iter().chain(referenced.keys().copied()).collect();
    let mut media = crate::content::media_load::PageMedia::on(stages, words);
    media
        .read(state, viewer, media_ids, &shown_on, &mut files)
        .await;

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

    PageResolution {
        files,
        references,
        media,
    }
}

/// One referenced item as the template reads it (see [`ReferencedItems`]):
/// `{id, title, type, url, files, image, caption, credit}`, its files those of `files` its own
/// File and Media fields name, in field order. A media item keeps the alt text
/// it has: none says its image is decorative.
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
        .filter(|d| draws_files(d))
        .flat_map(|d| {
            let own_alt = crate::content::media_field::is_media_field(d);
            crate::content::file_refs::file_field_ids(item.fields.get(&d.field_name))
                .into_iter()
                .map(move |id| (id, own_alt))
        })
        .filter_map(|(id, own_alt)| Some((files.get(&id).cloned()?, own_alt)))
        .map(|(mut file, own_alt)| {
            if own_alt {
                return file;
            }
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
    // The media item's caption through its own text format, and its credit.
    // Only an image can show them, so only an item with one pays for the format.
    let caption = (!image.is_null())
        .then(|| item.fields.get("field_caption"))
        .flatten()
        .and_then(crate::display::prepare::caption);
    let credit = item
        .fields
        .get("field_credit")
        .and_then(|v| {
            v.as_str()
                .or_else(|| v.get("value").and_then(|v| v.as_str()))
        })
        .map(str::trim)
        .filter(|c| !c.is_empty());
    serde_json::json!({
        "id": item.id,
        "title": item.title,
        "type": item.item_type,
        // Null for an item with no page of its own: a media item, a tag.
        "url": (item.kind == crate::content::kind::CONTENT_CODE)
            .then(|| format!("/item/{}", item.id)),
        "files": entries,
        "image": image,
        "caption": caption,
        "credit": credit,
    })
}

/// Whether `field` names what a page's files hold: a File field's files, or a
/// Media field's media items.
fn draws_files(field: &trovato_sdk::types::FieldDefinition) -> bool {
    crate::content::file_refs::is_file_field(field)
        || crate::content::media_field::is_media_field(field)
}

/// The File and Media field values of `fields` as a template reads them
/// (`referenced_files`): keyed by field name, each the field's servable files
/// from `files`, in the field's order. A field with none is left out.
fn files_by_field(
    fields: &serde_json::Value,
    content_type_fields: &[trovato_sdk::types::FieldDefinition],
    files: &PageFiles,
) -> std::collections::HashMap<String, Vec<serde_json::Value>> {
    content_type_fields
        .iter()
        .filter(|d| draws_files(d))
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

    // `create {type} content`, or for a media type the media rule's create.
    if !state
        .items()
        .may_create_type(&item_type, &user)
        .await
        .map_err(|e| AppError::internal_ctx(e, "add item form"))?
    {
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
/// or `posted` under `preview` when it asked for a preview.
#[allow(clippy::too_many_arguments)]
async fn item_form_page(
    state: &AppState,
    session: &Session,
    user: &UserContext,
    content_type: &trovato_sdk::types::ContentTypeDefinition,
    item: Option<&crate::models::Item>,
    posted: Option<&crate::content::submission::PostedForm>,
    errors: &[crate::form::ValidationError],
    preview: Option<super::item_form::Preview>,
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
        posted,
        preview.as_ref(),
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
    if let Some(preview) = &preview {
        context.insert("preview_html", &preview.html);
    }
    if let Some(item) = item
        && let Some(lock) = take_edit_lock(state, user, item.id).await
    {
        context.insert("content_lock", &lock);
    }
    // What has no page of its own has its bar on its form.
    if let Some(item) = item
        && item.kind != crate::content::kind::CONTENT_CODE
    {
        let tasks = Box::pin(super::item_tasks::form_tasks(state, user, item)).await;
        context.insert(super::item_tasks::ITEM_TASKS_KEY, &tasks);
    }
    // Where else the item is changed (B431): notices, never a refusal.
    if let Some(item) = item {
        let working = super::helpers::viewer_stage(state, user, session).await;
        let notices = super::stage_ui::edit_notices(state, user, working, item.id).await;
        context.insert("stage_notices", &notices);
    }
    // Boxed, as on the item's page: the form and the page around it are deep
    // enough together to fill a test thread's stack.
    Box::pin(super::helpers::inject_site_context(
        state,
        session,
        &mut context,
        &action,
    ))
    .await;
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
enum Submitted<'a> {
    /// Save this, with (for a form) its uploads, then dispatch
    /// `tap_form_submit` for it.
    Fields(
        Option<serde_json::Value>,
        Option<Box<super::item_form::Processed<'a>>>,
    ),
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

async fn submitted_fields<'a>(
    state: &AppState,
    session: &Session,
    headers: &HeaderMap,
    user: &UserContext,
    content_type: &trovato_sdk::types::ContentTypeDefinition,
    item: Option<&crate::models::Item>,
    request: &'a ItemSubmission,
) -> Result<Submitted<'a>, AppError> {
    let Some(ref post) = request.posted else {
        crate::routes::helpers::require_csrf_header(session, headers)
            .await
            .map_err(|_| AppError::forbidden("Invalid or missing CSRF token"))?;
        check_json_fields(content_type, request.fields.as_ref(), item, user)?;
        validate_json_fields(state, user, content_type, request, item.map(|i| i.id)).await?;
        return Ok(Submitted::Fields(request.fields.clone(), None));
    };
    let posted = &post.form;
    match super::item_media::searches(state, session, user, content_type, item, posted).await {
        Ok(false) => {}
        // Media were asked for: the form again, listing what is found.
        Ok(true) => {
            return Ok(Submitted::Refused(
                item_form_page(
                    state,
                    session,
                    user,
                    content_type,
                    item,
                    Some(posted),
                    &[],
                    None,
                )
                .await?,
            ));
        }
        Err(_) => return Err(AppError::forbidden("Invalid or missing CSRF token")),
    }
    match super::item_form::process(state, session, user, content_type, item, post).await {
        // A preview: the submission rendered above the form shown again,
        // and nothing saved.
        Ok(processed) if super::item_form::wants_preview(posted) => {
            let fields = processed.without_uploads();
            let title = posted.get("title").unwrap_or_default().trim().to_string();
            let preview = super::item_form::render_preview(
                state,
                user,
                content_type,
                item,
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
        Ok(mut processed) => Ok(Submitted::Fields(
            Some(serde_json::Value::Object(std::mem::take(
                &mut processed.fields,
            ))),
            Some(Box::new(processed)),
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
/// page, at its alias when it has one ([`super::helpers::item_landing`]), with
/// `message` (`{type}` and `{title}` filled in) shown there. Drupal lands on
/// the saved post the same way.
pub(crate) async fn saved_landing(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    content_type: &trovato_sdk::types::ContentTypeDefinition,
    item: &crate::models::Item,
    message: &'static str,
) -> Response {
    let msg = crate::i18n::UiMessage::new(message)
        .arg("type", content_type.label.clone())
        .arg("title", item.title.clone());
    super::flash::set(session, super::flash::Level::Status, msg).await;
    axum::response::Redirect::to(&super::helpers::item_landing(state, viewer, item.id).await)
        .into_response()
}

/// Create a new item.
async fn create_item(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    token: Option<Extension<crate::middleware::api_token::ApiTokenAuth>>,
    Extension(lang): Extension<ResolvedLanguage>,
    Path(item_type): Path<String>,
    request: ItemSubmission,
) -> Result<Response, AppError> {
    let user = get_user_context(&session, &state).await;

    // Check permission: `create {type} content`, or for a media type the
    // media rule's create.
    if !state
        .items()
        .may_create_type(&item_type, &user)
        .await
        .map_err(|e| AppError::internal_ctx(e, "create item"))?
    {
        return Err(super::helpers::refusal_for(&user, "Access denied"));
    }

    // Check content type exists
    let Some(content_type) = state.content_types().get(&item_type) else {
        return Err(AppError::not_found("content type"));
    };

    let (fields, mut processed) = match submitted_fields(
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
        Submitted::Fields(fields, processed) => (fields, processed),
        Submitted::Refused(page) => return Ok(page),
    };

    let language = lang.0;
    // No stage: the default stage. Another is a move from the default, which
    // the service decides.
    let stage_id = request.requested_stage()?;

    // A create needs a title; on the JSON path this was previously enforced by
    // serde's required field, so the error is kept a 400 either way. A type
    // whose rules or title constraints judge an empty title leave it to that
    // judgement, which every write path runs and answers with a 422.
    let title = match request
        .title
        .as_deref()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
    {
        Some(title) => title,
        None if super::item_form::type_rules(&state, &item_type)
            .await
            .judges_empty_title() =>
        {
            String::new()
        }
        None => return Err(AppError::bad_request("Title is required")),
    };
    check_title_length(&title)?;

    let publishing = form_publishing(&state, &request).await?;
    // An empty box takes the author's own default, as no field does.
    let retention = request.retention()?.flatten();
    // The files are stored last: nothing but the save itself can refuse it now.
    let sent = processed
        .as_mut()
        .map(|p| std::mem::take(&mut p.uploads))
        .unwrap_or_default();
    let uploads = match super::item_media::store(&state, &user, sent).await {
        Ok(uploads) => uploads,
        Err(errors) => {
            return item_form_page(
                &state,
                &session,
                &user,
                &content_type,
                None,
                request.posted(),
                &errors,
                None,
            )
            .await;
        }
    };
    let created = serde_json::json!({
        "uploads": uploads,
        "content_type": item_type,
        "title": title,
        "status": request.status,
        "fields": fields,
        "log": request.log,
        "promote": publishing.promote,
        "sticky": publishing.sticky,
        "author_id": publishing.author_id,
        "created": publishing.created,
        "language": language,
        "stage_id": stage_id,
        "moderation_state": request.moderation_state,
        "comment_mode": request.comment_mode,
        "retention_days": retention,
        // The address, written with the item; none (or an empty box) leaves
        // the type's automatic one.
        "url_alias": request.url_alias,
    });
    let saved = super::web_tool::run_for(
        &state,
        user.id,
        token.as_ref().map(|t| &t.0),
        "item_create",
        created,
    )
    .await
    .and_then(super::web_tool::item_of);
    if saved.is_err() {
        super::item_media::discard(&state, &uploads).await;
    }
    let item = match saved {
        Ok(item) => item,
        // A value refused (an address another item holds, a field's check)
        // comes back on the form, beside the field it names; a write gate
        // stays the 403 it is on every write.
        Err(e) => {
            if let (Some(posted), true, Some(errors)) = (
                request.posted(),
                matches!(e, crate::tools::ToolError::InvalidInput { .. }),
                super::web_tool::form_errors(&e),
            ) {
                return item_form_page(
                    &state,
                    &session,
                    &user,
                    &content_type,
                    None,
                    Some(posted),
                    &errors,
                    None,
                )
                .await;
            }
            return Err(super::web_tool::app_error(&e));
        }
    };

    if let Some(posted) = request.posted() {
        super::item_form::apply_menu(&state, &session, &user, &item, posted).await;
    }

    if let Some(processed) = processed {
        state
            .forms()
            .submitted(
                &processed.form_state,
                &processed.posted,
                Some(item.id),
                &super::item_form::tap_state(&state, &user),
            )
            .await;
    }

    // A browser's form lands on the new item with the message; an API
    // client gets the item as JSON, as it always has.
    if request.posted.is_some() {
        super::stage_ui::flash_saved_in_stage(&state, &session, item.stage_id).await;
        super::item_form::flash_hidden_media(&state, &session, &user, &item).await;
        return Ok(saved_landing(
            &state,
            &session,
            &user,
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
        .filter(|_| state.is_plugin_enabled(crate::plugin::names::CONTENT_LOCKING))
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
    let item = state.items().load_shown(item_id).await.ok().flatten()?;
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
    let Some(posted) = request.posted() else {
        return Ok(super::item_form::Publishing::default());
    };
    super::item_form::requested_publishing(state, posted)
        .await
        .map_err(|errors| {
            let messages: Vec<String> = errors.into_iter().map(|e| e.message).collect();
            AppError::bad_request(messages.join(" "))
        })
}

/// Refuse a user who may not edit the item, as the item page and the revision
/// pages refuse: 404 when they may not see it either, so a 403 never confirms
/// that an unseen item exists, and 403 when they may. One who may edit passes
/// even without a view grant, as an author with `edit own content` on their own
/// unpublished item does.
async fn refuse_unless_may_edit(
    state: &AppState,
    user: &UserContext,
    item: &Item,
) -> Result<(), AppError> {
    let items = state.items();
    if items
        .check_access(item, "edit", user)
        .await
        .unwrap_or(false)
    {
        return Ok(());
    }
    if !items
        .check_access(item, "view", user)
        .await
        .unwrap_or(false)
    {
        return Err(AppError::not_found_id("item", item.id));
    }
    Err(super::helpers::refusal_for(user, "Access denied"))
}

/// Where a comment is edited, for an item form asked for one or posted for one: its own
/// form, which keeps from its editor what they may not see of it. `None` for any other
/// item.
pub(super) fn comments_own_form(item: &Item) -> Option<Response> {
    (item.kind == crate::content::kind::COMMENT_CODE).then(|| {
        let prefix = crate::i18n::request_language_prefix();
        Redirect::to(&format!("{prefix}/comment/{}/edit", item.id)).into_response()
    })
}

/// Display edit item form.
async fn edit_item_form(
    State(state): State<AppState>,
    session: Session,
    PageId(id): PageId<Uuid>,
) -> Result<Response, AppError> {
    let user = get_user_context(&session, &state).await;
    // In a stage the form edits the stage's version of the item (B441).
    let stage = super::helpers::viewer_stage(&state, &user, &session).await;

    let item = Box::pin(state.items().load_in_stage(id, stage))
        .await
        .map_err(|e| AppError::internal_ctx(e, "load item"))?
        .ok_or_else(|| AppError::not_found("Item"))?;

    Box::pin(refuse_unless_may_edit(&state, &user, &item)).await?;
    if let Some(own) = comments_own_form(&item) {
        return Ok(own);
    }

    let content_type = state
        .content_types()
        .get_or_load(&item.item_type)
        .await
        .map_err(|e| AppError::internal_ctx(e, "load the item's type"))?
        .ok_or_else(|| AppError::not_found("content type"))?;

    Box::pin(item_form_page(
        &state,
        &session,
        &user,
        &content_type,
        Some(&item),
        None,
        &[],
        None,
    ))
    .await
}

/// Update an existing item.
async fn update_item(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    token: Option<Extension<crate::middleware::api_token::ApiTokenAuth>>,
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

    // A form body is built over the stored fields, so it needs the item and its
    // type; a JSON body is sent as is. The edit decision comes before the form
    // pipeline, which re-renders the form from the stored item.
    let (fields, mut processed) = if request.posted.is_some() {
        refuse_unless_may_edit(&state, &user, &stored).await?;
        if let Some(own) = comments_own_form(&stored) {
            return Ok(own);
        }
        let content_type = state
            .content_types()
            .get_or_load(&stored.item_type)
            .await
            .map_err(|e| AppError::internal_ctx(e, "load the item's type"))?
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
            Submitted::Fields(fields, processed) => (fields, processed),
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
            // A comment's field that they may not edit is refused by its name when it
            // is saved: judged here, a guess of what it holds would be told from another.
            let mut judged = request.fields.clone();
            if stored.kind == crate::content::kind::COMMENT_CODE
                && let Some(fields) = judged.as_mut().and_then(|f| f.as_object_mut())
            {
                let names: Vec<String> = fields.keys().cloned().collect();
                let items = state.items();
                let may = items
                    .accessible_fields_of(&user, &stored, &names, "edit")
                    .await;
                fields.retain(|name, _| may.contains(name));
            }
            check_json_fields(&content_type, judged.as_ref(), Some(&stored), &user)?;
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

    // Another editor's lock refuses the save; the caller's own is let go once
    // the save lands.
    if let Some(refusal) = lock_conflict(&state, &user, id).await {
        return Err(refusal);
    }

    // The retention window is on the item row, so a stage's own edit of a Live
    // item leaves it: the tool refuses a different one from a stage. An empty
    // box clears it, which the tool spells 0.
    let requested_retention = request.retention()?;
    // The files are stored last: nothing but the save itself can refuse it now.
    let sent = processed
        .as_mut()
        .map(|p| std::mem::take(&mut p.uploads))
        .unwrap_or_default();
    let uploads = match super::item_media::store(&state, &user, sent).await {
        Ok(uploads) => uploads,
        Err(errors) => {
            let content_type = state
                .content_types()
                .get(&stored.item_type)
                .ok_or_else(|| AppError::not_found("content type"))?;
            return item_form_page(
                &state,
                &session,
                &user,
                &content_type,
                Some(&stored),
                request.posted(),
                &errors,
                None,
            )
            .await;
        }
    };
    let updated = serde_json::json!({
        "id": id,
        "uploads": uploads,
        "title": request.title,
        "status": request.status,
        "fields": fields,
        "log": request.log,
        "promote": publishing.promote,
        "sticky": publishing.sticky,
        "author_id": publishing.author_id,
        "created": publishing.created,
        "stage_id": stage_id,
        "write_stage": stage,
        "moderation_state": request.moderation_state,
        "comment_mode": request.comment_mode,
        "retention_days": requested_retention.map(|days| days.unwrap_or(0)),
        // The address, on the stage only for a save in one: an empty box
        // removes it there, and Live's stays until the stage is published.
        "url_alias": request.url_alias,
    });
    let saved = super::web_tool::run_for(
        &state,
        user.id,
        token.as_ref().map(|t| &t.0),
        "item_update",
        updated,
    )
    .await
    .and_then(super::web_tool::item_of);
    if saved.is_err() {
        super::item_media::discard(&state, &uploads).await;
    }
    match saved {
        Ok(item) => {
            release_edit_lock(&state, &user, id).await;
            if let Some(posted) = request.posted() {
                super::item_form::apply_menu(&state, &session, &user, &item, posted).await;
            }

            if let Some(processed) = processed {
                state
                    .forms()
                    .submitted(
                        &processed.form_state,
                        &processed.posted,
                        Some(item.id),
                        &super::item_form::tap_state(&state, &user),
                    )
                    .await;
            }

            if request.posted.is_some()
                && let Some(content_type) = state.content_types().get(&item.item_type)
            {
                super::stage_ui::flash_saved_in_stage(&state, &session, item.stage_id).await;
                super::item_form::flash_hidden_media(&state, &session, &user, &item).await;
                return Ok(saved_landing(
                    &state,
                    &session,
                    &user,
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
        Err(crate::tools::ToolError::NotFound { .. }) => {
            // The tool answers a denied edit as "not found" so an API caller
            // learns nothing; this route has always told an item that exists
            // but may not be edited (403) from one that does not (404).
            if state
                .items()
                .load_in_stage(id, stage)
                .await
                .ok()
                .flatten()
                .is_some()
            {
                Err(AppError::forbidden("Access denied"))
            } else {
                Err(AppError::not_found_id("item", id))
            }
        }
        Err(e) => {
            // A value refused (an address another item holds, a field's
            // check) comes back on the form, beside the field it names; a
            // write gate stays the 403 it is on every write.
            if let (Some(posted), true, Some(errors), Some(content_type)) = (
                request.posted(),
                matches!(e, crate::tools::ToolError::InvalidInput { .. }),
                super::web_tool::form_errors(&e),
                state.content_types().get(&stored.item_type),
            ) {
                return item_form_page(
                    &state,
                    &session,
                    &user,
                    &content_type,
                    Some(&stored),
                    Some(posted),
                    &errors,
                    None,
                )
                .await;
            }
            Err(super::web_tool::app_error(&e))
        }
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
    let Some(item) = state.items().load_shown(id).await.ok().flatten() else {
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
    let item_path = super::helpers::item_landing(state, viewer, item.id).await;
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
    PageId(id): PageId<Uuid>,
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
    token: Option<Extension<crate::middleware::api_token::ApiTokenAuth>>,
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

    match super::web_tool::run_for(
        &state,
        user.id,
        token.as_ref().map(|t| &t.0),
        "item_delete",
        serde_json::json!({ "id": id }),
    )
    .await
    {
        Ok(_) => Ok(Json(serde_json::json!({"deleted": true})).into_response()),
        Err(crate::tools::ToolError::NotFound { .. }) => {
            // The tool hides an item the caller may not delete as not found;
            // this route has always told that (403, or 401 signed out) apart.
            if state.items().load_shown(id).await.ok().flatten().is_some() {
                Err(super::helpers::refusal_for(&user, "Access denied"))
            } else {
                Err(AppError::not_found_id("item", id))
            }
        }
        Err(crate::tools::ToolError::Forbidden { .. }) => {
            Err(super::helpers::refusal_for(&user, "Access denied"))
        }
        Err(e) => Err(e.to_app_error()),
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
    match super::web_tool::run(
        state,
        viewer.id,
        "item_delete",
        serde_json::json!({ "id": id }),
    )
    .await
    {
        Ok(_) => {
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
        Err(crate::tools::ToolError::NotFound { .. }) => super::helpers::render_not_found(),
        // A media item in use: its own delete in the media library says by what.
        Err(crate::tools::ToolError::Conflict { .. }) => super::helpers::error_page(
            axum::http::StatusCode::CONFLICT,
            "The media item is in use by a published item or an open stage revision. \
             Delete it from the media library, which lists its uses.",
        ),
        Err(e) => {
            tracing::error!(error = %e, item_id = %id, "failed to delete an item");
            super::helpers::render_server_error("Failed to delete the item.")
        }
    }
}

/// Whose versions a revision page shows: an item's own, or one language's of it
/// (`routes::admin_translation`). The pages are the same; the addresses and some
/// of the words are not.
pub(super) struct History {
    /// The item, or the one that is translated.
    pub item: crate::models::Item,
    /// The versions the page asked for, cut to the fields the viewer may see.
    pub revisions: Vec<crate::models::ItemRevision>,
    /// The version that is current.
    pub current: Option<Uuid>,
    /// The draft of a language that waits beside it.
    pub waiting: Option<Uuid>,
    /// Where the pages are: the list is at `{base}/revisions`.
    pub base: String,
    /// What the admin shell places them by, `base` where they have their place
    /// by address.
    pub nav: String,
    /// Whether the viewer may open the form of the language.
    pub may_open: bool,
    /// The language whose versions they are, by its code and its name.
    pub language: Option<(String, String)>,
}

impl From<ItemRevisions> for History {
    fn from(ItemRevisions { item, revisions }: ItemRevisions) -> Self {
        Self {
            current: item.current_revision_id,
            waiting: None,
            base: format!("/item/{}", item.id),
            nav: format!("/item/{}", item.id),
            may_open: false,
            item,
            revisions,
            language: None,
        }
    }
}

impl History {
    /// What every revision template needs, for the page `page` of these.
    fn context(&self, page: &str) -> tera::Context {
        let mut context = tera::Context::new();
        context.insert("path", &format!("{}/{page}", self.nav));
        context.insert("base", &self.base);
        context.insert("item_id", &self.item.id);
        context.insert("item_title", &self.item.title);
        context.insert(
            "item_has_page",
            &(self.item.kind == crate::content::kind::CONTENT_CODE),
        );
        if let Some((_, name)) = &self.language {
            context.insert("language_name", name);
        }
        context
    }

    /// The item's type's moderation workflow, which is its translations' too;
    /// `None` on a type that is not moderated.
    async fn workflow(
        &self,
        state: &AppState,
    ) -> Option<crate::content::moderation::ModerationWorkflow> {
        state
            .items()
            .moderation_workflow(&self.item.item_type)
            .await
    }

    /// Revision `revision` as the templates show it. On a type without a workflow
    /// one of a language that is not published is a draft, or was made by taking
    /// the language off the site
    /// ([`crate::content::translation_drafts::is_draft_state`]).
    fn summary(
        &self,
        revision: &crate::models::ItemRevision,
        authors: &std::collections::HashMap<Uuid, String>,
        workflow: Option<&crate::content::moderation::ModerationWorkflow>,
    ) -> serde_json::Value {
        let mut summary = revision_summary(revision, authors, self.current, workflow);
        if self.language.is_some() && revision.status != 1 {
            let state = revision.moderation_state.as_deref();
            let draft = crate::content::translation_drafts::is_draft_state(workflow, state);
            summary["off_site"] = match workflow {
                Some(_) => state.is_none().into(),
                None => (!draft).into(),
            };
            if workflow.is_none() && draft {
                summary["state"] = "Draft".into();
            }
        }
        summary["waits"] = serde_json::json!(self.waiting == Some(revision.id));
        summary
    }
}

/// What a revision list offers and says beside the versions.
#[derive(Default)]
pub(super) struct Offers {
    /// Whether the viewer may go back to a version.
    pub revert: bool,
    /// Whether the viewer may delete one.
    pub delete: bool,
    /// What a row says of going back to its version, by version: keys of the
    /// row in the template.
    pub notes: std::collections::HashMap<Uuid, serde_json::Value>,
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

/// A revision as the revision templates show it. `workflow` is the item's
/// type's moderation workflow, `None` on a type that is not moderated.
fn revision_summary(
    revision: &crate::models::ItemRevision,
    authors: &std::collections::HashMap<Uuid, String>,
    current: Option<Uuid>,
    workflow: Option<&crate::content::moderation::ModerationWorkflow>,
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
        "state": workflow.and_then(|w| {
            revision.moderation_state.as_deref().map(|s| w.label(s))
        }),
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
    PageId(id): PageId<Uuid>,
) -> Response {
    let loaded = match revisions_for_session(&state, &session, id, RevisionSelection::All).await {
        Ok(loaded) => loaded,
        Err(refusal) => return refusal,
    };

    // What each row offers. A revert is an edit of the item; a delete needs
    // `delete revisions` and delete access. The submit decides both again.
    let viewer = get_user_context(&session, &state).await;
    let mut offers = Offers {
        revert: state
            .items()
            .check_access(&loaded.item, "edit", &viewer)
            .await
            .unwrap_or(false),
        delete: state
            .items()
            .may_delete_revisions(&loaded.item, &viewer)
            .await
            .unwrap_or(false),
        ..Default::default()
    };
    // Going back changes what is the same in every language, so a row says
    // which other languages it would change.
    if offers.revert {
        let changes = state
            .items()
            .languages_changed_by_revert(&loaded.item, &loaded.revisions, &viewer)
            .await;
        match changes {
            Ok(changes) if changes.is_empty() => {}
            Ok(changes) => {
                let names = crate::models::Language::names(state.db()).await;
                let definitions = state.items().field_definitions(&loaded.item.item_type);
                offers.notes = changes
                    .into_iter()
                    .map(|(id, of)| {
                        let also: Vec<_> = told_together(&of, &definitions, &names)
                            .into_iter()
                            .map(|(languages, fields)| {
                                serde_json::json!({ "languages": languages, "fields": fields })
                            })
                            .collect();
                        (id, serde_json::json!({ "also_changes": also }))
                    })
                    .collect();
            }
            Err(e) => {
                tracing::error!(error = %e, item_id = %id, "failed to compare the item's languages");
                return super::helpers::render_server_error("Failed to load revisions");
            }
        }
    }
    history_page(&state, &session, &viewer, &loaded.into(), &offers, None).await
}

/// The list of the versions of `history`: pick two to compare, view one, and
/// what `offers` has. `more` is for a page that shows more than the versions.
pub(super) async fn history_page(
    state: &AppState,
    session: &Session,
    viewer: &UserContext,
    history: &History,
    offers: &Offers,
    more: Option<tera::Context>,
) -> Response {
    let base = &history.base;
    let revisions = &history.revisions;
    let authors = revision_authors(state, revisions).await;
    let workflow = history.workflow(state).await;
    let mut rev_data: Vec<serde_json::Value> = revisions
        .iter()
        .map(|rev| history.summary(rev, &authors, workflow.as_ref()))
        .collect();
    for ((row, rev), (n, of)) in rev_data
        .iter_mut()
        .zip(revisions)
        .zip(same_second_places(revisions))
    {
        if of > 1 {
            row["same_second"] = serde_json::json!({ "n": n.to_string(), "of": of.to_string() });
        }
        if let Some(notes) = offers.notes.get(&rev.id).and_then(|n| n.as_object()) {
            for (name, note) in notes {
                row[name] = note.clone();
            }
        }
    }

    // The revert form, when some row offers a Revert.
    let revertible = revisions.iter().any(|r| Some(r.id) != history.current);
    // Only a signed-in viewer reaches the list; its forms are built for them.
    let account = match super::helpers::require_login(state, session).await {
        Ok(account) => account,
        Err(refusal) => return refusal,
    };
    let compare = crate::form::Form::new(COMPARE_FORM_ID)
        .method("get")
        .action(format!("{base}/revisions/compare"))
        .attribute("hidden", "hidden");
    let compare_form = match super::admin_form::render(state, session, &account, compare, &[]).await
    {
        Ok(html) => html,
        Err(response) => return response,
    };
    let revert_form = if offers.revert && revertible {
        let form = crate::form::Form::new(REVERT_FORM_ID)
            .action(format!("{base}/revisions"))
            .attribute("hidden", "hidden");
        match super::admin_form::render(state, session, &account, form, &[]).await {
            Ok(html) => Some(html),
            Err(response) => return response,
        }
    } else {
        None
    };

    let mut context = history.context("revisions");
    context.insert("may_revert", &offers.revert);
    context.insert("may_delete", &offers.delete);
    context.insert("revisions", &rev_data);
    context.insert("revert_form", &revert_form);
    context.insert("revert_form_id", REVERT_FORM_ID);
    context.insert("compare_form", &compare_form);
    context.insert("compare_form_id", COMPARE_FORM_ID);
    if let Some(more) = more {
        context.extend(more);
    }

    super::helpers::render_admin_template(state, viewer, "admin/revisions.html", context).await
}

/// Preview one past revision: its title and fields, rendered as the item page
/// renders them, without dispatching a view tap or writing anything.
async fn preview_revision(
    State(state): State<AppState>,
    session: Session,
    PageId((id, rev_id)): PageId<(Uuid, Uuid)>,
) -> Response {
    let which = RevisionSelection::Ids(&[rev_id]);
    let history: History = match revisions_for_session(&state, &session, id, which).await {
        Ok(loaded) => loaded.into(),
        Err(refusal) => return refusal,
    };
    let viewer = crate::routes::helpers::get_user_context(&session, &state).await;
    version_page(&state, &viewer, &history, None, None).await
}

/// One version of `history`, the first it holds, as the item page would show it.
/// `fields` are those of the page when they are not the version's alone, and
/// `left_behind` names what going back to it would not bring back.
pub(super) async fn version_page(
    state: &AppState,
    viewer: &UserContext,
    history: &History,
    fields: Option<&serde_json::Value>,
    left_behind: Option<String>,
) -> Response {
    let item = &history.item;
    let Some(revision) = history.revisions.first() else {
        return super::helpers::render_not_found();
    };

    let content_type_fields = state
        .content_types()
        .get(&item.item_type)
        .map(|ct| ct.fields.clone())
        .unwrap_or_default();
    let crate::display::load::Rendered {
        tree,
        stylesheets: page_stylesheets,
        scripts: page_scripts,
        page_root,
    } = render_item_fields(
        state,
        viewer,
        crate::display::load::Request {
            id: Some(item.id),
            item_type: &item.item_type,
            title: &revision.title,
            fields: fields.unwrap_or(&revision.fields),
            definitions: &content_type_fields,
            lens: crate::display::lens::FULL,
            language: history
                .language
                .as_ref()
                .map_or(&item.language, |(code, _)| code),
            stage: None,
            created: Some(item.created),
            changed: Some(revision.created),
            live: super::live_blocks::LiveMode::Preview,
        },
    )
    .await;
    let fields_html = tree.lens.html();
    let authors = revision_authors(state, &history.revisions).await;
    let workflow = history.workflow(state).await;

    let mut context = history.context(&format!("revisions/{}", revision.id));
    context.insert(
        "revision",
        &history.summary(revision, &authors, workflow.as_ref()),
    );
    context.insert("current_revision_id", &history.current);
    context.insert("left_behind", &left_behind);
    context.insert("may_open", &history.may_open);
    context.insert("fields_html", &fields_html);
    super::helpers::merge_page_assets(
        state.theme(),
        &mut context,
        &page_stylesheets,
        &page_scripts,
        state.runtime().map_tiles.as_ref(),
    );
    if let Some(page_root) = &page_root {
        context.insert("page_root", page_root);
    }

    super::helpers::render_admin_template(state, viewer, "admin/revision-preview.html", context)
        .await
}

/// The latest version of a moderated item: the draft ahead of its published
/// revision, rendered as a past revision is.
///
/// `GET /item/{id}/latest`. A user who may view the item and holds edit
/// access, `view revisions` or `view latest version` reads it; anyone else who
/// may view the item is refused, and one who may not gets 404. With no draft
/// ahead, the item itself is the latest version, and the page redirects there.
/// An item that is not content has no page, so its current version is shown
/// here, to everyone who may read the latest.
async fn latest_version(
    State(state): State<AppState>,
    session: Session,
    PageId(id): PageId<Uuid>,
) -> Result<Response, AppError> {
    let viewer = get_user_context(&session, &state).await;
    let items = state.items();
    let item = items
        .load_shown(id)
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
    let draft = items
        .latest_version(&item, &viewer)
        .await
        .map_err(|e| AppError::internal_ctx(e, "load the latest version"))?;
    let ahead = draft.is_some();
    let mut revision = match (draft, item.current_revision_id) {
        (Some(draft), _) => draft,
        (None, _) if item.kind == crate::content::kind::CONTENT_CODE => {
            return Ok(Redirect::to(&format!("/item/{id}")).into_response());
        }
        (None, Some(current)) => Item::get_revision(state.db(), current)
            .await
            .map_err(|e| AppError::internal_ctx(e, "load the current version"))?
            .ok_or_else(|| AppError::not_found("Item"))?,
        (None, None) => return Err(AppError::not_found("Item")),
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
            .accessible_fields_of(&viewer, &item, &names, "view")
            .await
            .into_iter()
            .collect();
        fields.retain(|name, _| visible.contains(name));
    }
    let crate::display::load::Rendered {
        tree,
        stylesheets: page_stylesheets,
        scripts: page_scripts,
        page_root,
    } = render_item_fields(
        &state,
        &viewer,
        crate::display::load::Request {
            id: Some(item.id),
            item_type: &item.item_type,
            title: &revision.title,
            fields: &revision.fields,
            definitions: &content_type_fields,
            lens: crate::display::lens::FULL,
            language: &item.language,
            stage: None,
            created: Some(item.created),
            changed: Some(revision.created),
            live: super::live_blocks::LiveMode::Preview,
        },
    )
    .await;
    let fields_html = tree.lens.html();
    let authors = revision_authors(&state, std::slice::from_ref(&revision)).await;
    let workflow = items.moderation_workflow(&item.item_type).await;
    let latest_state = workflow
        .as_ref()
        .map(|w| {
            w.label(&w.state_of(revision.moderation_state.as_deref(), revision.status))
                .to_lowercase()
        })
        .unwrap_or_default();

    let mut context = tera::Context::new();
    context.insert("path", &format!("/item/{id}/latest"));
    context.insert("base", &format!("/item/{id}"));
    context.insert("item_id", &id);
    context.insert("item_title", &item.title);
    context.insert(
        "item_has_page",
        &(item.kind == crate::content::kind::CONTENT_CODE),
    );
    context.insert(
        "revision",
        &revision_summary(
            &revision,
            &authors,
            item.current_revision_id,
            workflow.as_ref(),
        ),
    );
    context.insert("current_revision_id", &item.current_revision_id);
    // Set only for a draft: what the page says of it is not true of the
    // current version.
    if ahead {
        context.insert("latest_state", &latest_state);
    }
    context.insert("fields_html", &fields_html);
    super::helpers::merge_page_assets(
        state.theme(),
        &mut context,
        &page_stylesheets,
        &page_scripts,
        state.runtime().map_tiles.as_ref(),
    );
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
pub(super) struct CompareQuery {
    pub from: Uuid,
    pub to: Uuid,
}

/// Compare two revisions of an item, field by field.
async fn compare_revisions(
    State(state): State<AppState>,
    session: Session,
    PageId(id): PageId<Uuid>,
    Query(query): Query<CompareQuery>,
) -> Response {
    let which = RevisionSelection::Ids(&[query.from, query.to]);
    let history: History = match revisions_for_session(&state, &session, id, which).await {
        Ok(loaded) => loaded.into(),
        Err(refusal) => return refusal,
    };
    let viewer = crate::routes::helpers::get_user_context(&session, &state).await;
    comparison_page(&state, &viewer, &history).await
}

/// The comparison of the two versions `history` holds.
///
/// Computed from the two filtered `fields` snapshots by
/// [`crate::content::revision_compare::compare_revisions`]; the older of the two
/// is always the left side, whichever order they were picked in.
pub(super) async fn comparison_page(
    state: &AppState,
    viewer: &UserContext,
    history: &History,
) -> Response {
    let [first, second] = history.revisions.as_slice() else {
        return super::helpers::render_not_found();
    };
    let (from, to) = if (second.created, second.id) < (first.created, first.id) {
        (second, first)
    } else {
        (first, second)
    };

    let content_type_fields = state
        .content_types()
        .get(&history.item.item_type)
        .map(|ct| ct.fields.clone())
        .unwrap_or_default();
    let comparison = crate::content::revision_compare::compare_revisions(
        &from.title,
        &from.fields,
        &to.title,
        &to.fields,
        &content_type_fields,
    );
    let authors = revision_authors(state, &history.revisions).await;
    let workflow = history.workflow(state).await;

    let mut context = history.context("revisions/compare");
    context.insert("from", &history.summary(from, &authors, workflow.as_ref()));
    context.insert("to", &history.summary(to, &authors, workflow.as_ref()));
    context.insert("comparison", &comparison);

    super::helpers::render_admin_template(state, viewer, "admin/revision-compare.html", context)
        .await
}

/// Check a submission of the revision form `form_id` from the session's
/// user: the form pipeline's token and saved state. `Err` is the response
/// that refuses it.
pub(super) async fn check_revision_form(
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
pub(super) async fn revision_form_submitted(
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

    let revert = serde_json::json!({ "id": id, "revision_id": rev_id });
    match super::web_tool::run(&state, user.id, "item_revert", revert).await {
        Ok(_) => {
            revision_form_submitted(&state, &user, &form_state, &posted).await;
            Ok(Redirect::to(&format!("/item/{id}/revisions")).into_response())
        }
        Err(e) => Ok(super::web_tool::refusal(
            &e,
            "You may not revert this item.",
        )),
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
    PageId((id, rev_id)): PageId<(Uuid, Uuid)>,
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
    let workflow = state.items().moderation_workflow(&item.item_type).await;
    let summary = revision_summary(
        revision,
        &authors,
        item.current_revision_id,
        workflow.as_ref(),
    );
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
    context.insert(
        "item_has_page",
        &(item.kind == crate::content::kind::CONTENT_CODE),
    );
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

    let revision = serde_json::json!({ "id": id, "revision_id": rev_id });
    match super::web_tool::run(&state, user.id, "item_revision_delete", revision).await {
        Ok(_) => {
            revision_form_submitted(&state, &user, &form_state, &posted).await;
            Ok(Redirect::to(&format!("/item/{id}/revisions")).into_response())
        }
        Err(crate::tools::ToolError::NotFound { .. }) => Err(AppError::not_found("Revision")),
        Err(crate::tools::ToolError::Forbidden { .. }) => Err(super::helpers::refusal_for(
            &user,
            "You may not delete this item's revisions.",
        )),
        Err(crate::tools::ToolError::Conflict { .. }) => Err(AppError::conflict(
            "The current revision cannot be deleted.",
        )),
        Err(e) => Err(e.to_app_error()),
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
///
/// A content item, or a media or tile item to whoever may see it (a tile item
/// to who may open the tile screens, BG15 part 13). A comment redirects to its
/// own resource, a tag and a profile to their pages ([`own_address`]); any
/// other kind is a 404.
async fn get_item_api(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<Uuid>,
    Query(query): Query<GetItemQuery>,
) -> Result<Response, AppError> {
    // Load item through the shared access-aware seam (FR-8 Story 3.3): enforces
    // item-level access (absent ⇒ 404) and drops fields this viewer may not see.
    let user = get_user_context(&session, &state).await;
    require_access_content(&user)?;
    let stage = super::helpers::viewer_stage(&state, &user, &session).await;
    let item = state
        .items()
        .load_to_view(id, stage)
        .await
        .map_err(|e| AppError::internal_ctx(e, "load item"))?
        .ok_or_else(|| AppError::not_found_id("item", id))?;
    if item.kind != crate::content::kind::CONTENT_CODE
        && item.kind != crate::content::kind::MEDIA_CODE
        && item.kind != crate::content::kind::TILE_CODE
    {
        return match own_address(&state, &user, &item, ItemAddress::Json).await {
            Some(address) => Ok(moved_to(address)),
            None => Err(AppError::not_found_id("item", id)),
        };
    }
    let mut item = state
        .items()
        .filter_loaded(item, &user, "view")
        .await
        .map_err(|e| AppError::internal_ctx(e, "load item"))?
        .ok_or_else(|| AppError::not_found_id("item", id))?;
    crate::display::link_targets::settle_items(
        &state,
        &user,
        std::slice::from_mut(&mut item),
        &state.default_language(),
    )
    .await;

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
    })
    .into_response())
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
    let mut items = state
        .items()
        .filter_page_for_view(items, &user, "view", page_len)
        .await;
    crate::display::link_targets::settle_items(
        &state,
        &user,
        &mut items,
        &state.default_language(),
    )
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
// `FieldType::File` is deprecated for new fields; its values work for all of 1.x.
#[allow(deprecated)]
mod tests {
    use super::{PageFiles, referenced_item_entry};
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
            kind: 0,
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
    fn a_referenced_item_that_is_not_content_has_no_url() {
        let mut item = media("Title", json!({}));
        item.kind = crate::content::kind::MEDIA_CODE;
        let entry = referenced_item_entry(&item, &media_fields(), &PageFiles::default());
        assert!(entry["url"].is_null(), "{entry}");
        assert_eq!(entry["title"], "Title");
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
}
