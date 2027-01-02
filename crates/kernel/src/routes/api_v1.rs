//! The versioned JSON API (v1): every kernel JSON route, under `/api/v1`.
//!
//! [`kernel_api`] is the list; the routes themselves are declared beside
//! their handlers, in their modules, through [`super::api::ApiRoutes`]. Every
//! list answers with [`Page`] (`{ data, total, page, per_page }`) and every
//! error with an [`AppError`](crate::error::AppError) body.

use axum::{
    Extension, Json, Router,
    extract::{Query, State},
    http::StatusCode,
    response::IntoResponse,
};
use serde::Serialize;
use std::collections::HashMap;
use tower_sessions::Session;
use uuid::Uuid;

use super::api::{ApiRoutes, doc};
use crate::file::service::{BrowseCursor, BrowseSort, FileStatus, MediaScope};
use crate::middleware::language::ResolvedLanguage;
use crate::pagination::{Page, PageParams};
use crate::state::AppState;

/// Every kernel JSON route, declared with its OpenAPI description.
///
/// The one list both the router ([`router`]) and the document
/// ([`crate::routes::route_metadata::RouteRegistry`]) are built from, so the
/// document lists exactly what is served.
pub fn kernel_api() -> ApiRoutes {
    kernel_api_for(crate::file::body_limit_for(
        crate::file::DEFAULT_UPLOAD_MAX_FILE_SIZE,
    ))
}

/// [`kernel_api`] with the request body limit the upload routes are served
/// with ([`crate::file::FileService::upload_body_limit`]). The limit changes
/// no route or document entry.
pub fn kernel_api_for(upload_body_limit: usize) -> ApiRoutes {
    ApiRoutes::new("api")
        .get(
            "/openapi.json",
            openapi_spec,
            doc("This document: the kernel's API and every enabled plugin's"),
        )
        .get(
            "/items/autocomplete",
            autocomplete_items,
            doc("Search items by type and title for autocomplete; the first page only")
                .required("type", "Content type machine name, or `category_term`")
                .required("q", "Title prefix search query")
                .paged(10, 50)
                .query(
                    "item_type",
                    "The content type whose reference field is being filled in: needed with \
                     type=category_term, and for a type that is not content (media, a tag)",
                )
                .query(
                    "field",
                    "The reference field being filled in, of `item_type`; `type` is its target",
                )
                .query(
                    "item",
                    "With type=category_term: the item being edited, if any",
                )
                .query(
                    "owner",
                    "With type=category_term: the form's value of the field's owner field, \
                     for a field limited to the item's owner",
                ),
        )
        .get(
            "/tags/autocomplete",
            autocomplete_tags,
            doc(
                "Search the tags of one category by label, for a category reference field's picker",
            )
            .required("category", "Category machine name")
            .required("q", "Label prefix search query")
            .query("limit", "Max results (default 10, max 50)"),
        )
        .get(
            "/media/browse",
            browse_media,
            doc("Browse the media library by cursor: each file with its media item's `media_id`, `type`, `alt` and `decorative`, and `next`")
                .query("type", "`image`, `document` or `all` (default)")
                .query("q", "Case-insensitive filename search")
                .query("sort", "`newest` (default), `oldest`, `name` or `size`")
                .query("after", "The `next` of the page before")
                .query("page", "Only 1; a higher page answers 400: follow `next` with `after`")
                .query("per_page", "Entries per page (default 24, max 100)")
                .query("limit", "Alias of per_page"),
        )
        .get(
            "/page-builder/components",
            list_page_builder_components,
            doc("The page builder component registry and page root fields"),
        )
        .post(
            "/page-builder/preview",
            preview_page_builder_component,
            doc("Render page builder components as a page would, one or a batch of up to 50 (`use page builder`)"),
        )
        .merge(super::item::api())
        .merge(super::admin_queue::api())
        .merge(super::search::api())
        .merge(super::api_search::api())
        .merge(super::api_stage::api())
        .merge(super::gather::api())
        .merge(super::batch::api())
        .merge(super::gather_export::api())
        .merge(super::api_token::api())
        .merge(super::api_tools::api())
        .merge(super::api_ai_assist::api())
        .merge(super::api_chat::api())
        .merge(super::assistant::api())
        .merge(super::category::api())
        .merge(super::comment::api())
        .merge(super::votes::api())
        .merge(super::lock::api())
        .merge(super::admin_redirect::api())
        .merge(super::file::block_editor_api(upload_body_limit))
}

/// Create the v1 API router: [`kernel_api`] under `/api/v1`.
pub fn router(state: &AppState) -> Router<AppState> {
    kernel_api_for(state.files().upload_body_limit()).into_router(state)
}

// -------------------------------------------------------------------------
/// Serve the OpenAPI 3.0 specification: the kernel's API routes and every
/// enabled plugin's `api` routes the live routes serve, built at startup
/// and again when the live routes skip one ([`AppState::openapi`]).
async fn openapi_spec(State(state): State<AppState>) -> impl IntoResponse {
    (
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        state.openapi().to_string(),
    )
}

/// Autocomplete endpoint for RecordReference fields.
///
/// `GET /api/v1/items/autocomplete?type=article&q=rust&per_page=10`
///
/// Returns a page of `{"id": "uuid", "title": "..."}` for items matching the
/// query.
/// For `type=category_term` the answer is category terms instead, in the same
/// shape, decided by `autocomplete_terms`.
///
/// Suggests content alone. A type of another kind (media, a tag) is answered
/// only for a reference field that declares it its target, named by
/// `item_type` and `field`, with the items the viewer may browse.
///
/// Answers as the viewer. The query is a coarse candidate filter — type, title
/// prefix, published — and
/// [`filter_page_for_view`](crate::content::ItemService::filter_page_for_view)
/// decides what
/// of that the caller may actually see. Without it the endpoint took no session
/// at all and `status = 1` was the whole rule, so any caller could enumerate
/// the titles of published items on internal stages a prefix at a time.
async fn autocomplete_items(
    State(state): State<AppState>,
    session: Session,
    Query(params): Query<HashMap<String, String>>,
    Query(paging): Query<PageParams>,
) -> impl IntoResponse {
    let item_type = params.get("type").map(String::as_str).unwrap_or("");
    let query = params.get("q").map(String::as_str).unwrap_or("");
    // Suggestions are the first page only: a widget narrows by typing more.
    let window = PageParams {
        page: None,
        offset: None,
        ..paging
    }
    .window(10, 50);
    let limit = window.per_page;
    let answer = |data: Vec<serde_json::Value>| {
        let total = data.len() as u64;
        Json(Page::new(data, total, window)).into_response()
    };

    if query.len() > crate::search::MAX_QUERY_LENGTH {
        return crate::error::AppError::bad_request(format!(
            "q exceeds maximum length of {} characters",
            crate::search::MAX_QUERY_LENGTH
        ))
        .into_response();
    }
    if item_type.is_empty() || query.is_empty() {
        return answer(Vec::new());
    }

    // Category terms are not items: a term reference field is answered from
    // the terms, as the field allows. See `autocomplete_terms`.
    if item_type == TERM_TARGET {
        let user = crate::routes::item::get_user_context(&session, &state).await;
        let results = autocomplete_terms(&state, &user, &params, query, limit).await;
        return answer(results);
    }

    // Over-fetch, bounded, so a page the seam thins out still has something in
    // it. Three times the asked-for page, capped: the cost of an access
    // decision is paid per candidate, and this is a keystroke-rate endpoint.
    let candidate_limit = (limit * 3).min(150);
    let user = crate::routes::item::get_user_context(&session, &state).await;

    // Grouped items the caller may not see are not candidates (B298b).
    let group = state
        .items()
        .listing_group_predicate(&user, Some(&[item_type.to_string()]))
        .await;
    let items = state.items();
    let candidates = if declares_target(&state, &params, item_type) {
        match items
            .reference_candidates(item_type, query, group.as_ref(), candidate_limit)
            .await
        {
            Ok(rows) => items.browsable(rows, &user).await,
            Err(e) => Err(e),
        }
    } else {
        items
            .title_prefix_candidates(item_type, query, group.as_ref(), candidate_limit)
            .await
    };
    match candidates {
        Ok(candidates) => {
            let page_size = usize::try_from(limit).unwrap_or(0);
            let visible = state
                .items()
                .filter_page_for_view(candidates, &user, "view", page_size)
                .await;
            let results: Vec<serde_json::Value> = visible
                .iter()
                .map(|item| {
                    serde_json::json!({
                        "id": item.id,
                        "title": item.title
                    })
                })
                .collect();
            answer(results)
        }
        Err(e) => {
            tracing::warn!(error = %e, "autocomplete query failed");
            answer(Vec::new())
        }
    }
}

/// Whether the request names (`item_type` and `field`) a reference field whose
/// declared target is `target`. Read from the types this server holds.
fn declares_target(state: &AppState, params: &HashMap<String, String>, target: &str) -> bool {
    use trovato_sdk::types::FieldType;
    let (Some(item_type), Some(field)) = (params.get("item_type"), params.get("field")) else {
        return false;
    };
    state.content_types().get(item_type).is_some_and(|t| {
        t.fields.iter().any(|f| {
            f.field_name == *field
                && matches!(&f.field_type, FieldType::RecordReference(to) if to == target)
        })
    })
}

/// The `RecordReference` target type of a category term field.
const TERM_TARGET: &str = "category_term";

/// The suggestions for a `category_term` reference field: terms whose name
/// starts with `q`, limited to what the field's save check accepts, for a
/// caller who may edit the field.
///
/// Terms are not items, so the item query above has nothing to say about
/// them. The widget sends the field it is filling in (`item_type`, `field`),
/// the item when it is editing one (`item`) and, for a field limited to the
/// item's owner, the current value of the owner field on the open form
/// (`owner`) — not the value stored on the item, which may be stale the
/// moment the editor changes it. The caller must be able to edit that field
/// as the item form decides it: the type's create permission, or edit access
/// to the item, and the field's own view and edit decisions. Without that
/// context, or without that access, the answer is empty.
///
/// Which vocabularies are searched is the field's: one limited to the item's
/// owner (`settings.vocabulary_owner`) searches the vocabularies
/// [`OwnerLimit::admits`](crate::content::owned_vocabulary::OwnerLimit::admits),
/// the rule the save path enforces; an open field searches the site-wide
/// vocabularies, never an owner's.
async fn autocomplete_terms(
    state: &AppState,
    user: &crate::tap::UserContext,
    params: &HashMap<String, String>,
    query: &str,
    limit: i64,
) -> Vec<serde_json::Value> {
    use crate::content::owned_vocabulary;
    use trovato_sdk::types::FieldType;

    let param = |key: &str| params.get(key).map(|v| v.trim()).filter(|v| !v.is_empty());
    let (Some(item_type), Some(field_name)) = (param("item_type"), param("field")) else {
        return Vec::new();
    };
    let Some(content_type) = state.content_types().get(item_type) else {
        return Vec::new();
    };
    let Some(field) = content_type.fields.iter().find(|f| {
        f.field_name == field_name
            && matches!(&f.field_type, FieldType::RecordReference(t) if t == TERM_TARGET)
    }) else {
        return Vec::new();
    };

    // The item, when the form is editing one, decided as the edit form is.
    let existing = match param("item") {
        Some(id) => {
            let Ok(id) = id.parse::<Uuid>() else {
                return Vec::new();
            };
            let Ok(Some(item)) = state.items().load_on_a_form(id, user).await else {
                return Vec::new();
            };
            if item.item_type != item_type
                || !state
                    .items()
                    .check_access(&item, "edit", user)
                    .await
                    .unwrap_or(false)
            {
                return Vec::new();
            }
            Some(item)
        }
        None => {
            if !state
                .items()
                .may_create_type(item_type, user)
                .await
                .unwrap_or(false)
            {
                return Vec::new();
            }
            None
        }
    };

    let limit_rule = owned_vocabulary::limit_of(&field.settings);
    let mut names = vec![field.field_name.clone()];
    if let Some(rule) = &limit_rule {
        names.push(rule.owner_field.clone());
    }
    // Decided on the item's own group context when the form edits one.
    let items = state.items();
    let (may_view, may_edit) = match &existing {
        Some(item) => items.field_access_to_edit(user, item, &names).await,
        None => (
            items
                .field_access_decisions(user, item_type, &names, "view")
                .await,
            items
                .field_access_decisions(user, item_type, &names, "edit")
                .await,
        ),
    };
    let editable = |name: &str| {
        may_view.get(name).copied().unwrap_or(false) && may_edit.get(name).copied().unwrap_or(false)
    };
    if !editable(&field.field_name) {
        return Vec::new();
    }

    let Ok(vocabularies) = state.categories().list_categories().await else {
        return Vec::new();
    };
    let vocabularies: Vec<String> = match &limit_rule {
        Some(rule) => {
            // The owner the save would see: the form's, when this editor may
            // write the owner field, else the stored one (the write gate
            // copies a field they may not edit back from the item).
            //
            // `owner` is read raw, not through `param`, because its absence
            // and its emptiness mean different things here. The widget sends
            // it, blank or not, whenever the field has an owner limit (see
            // `data-owner-field` in `record-ref.js`), so a blank value is the
            // owner field cleared on the open form: the save would see no
            // owner, not the one still stored on the item, and this must
            // match. Only a request that says nothing about `owner` at all —
            // no such field on the request, the form predates this context —
            // falls back to what is stored.
            let posted = params
                .get("owner")
                .map(|v| v.trim())
                .filter(|_| editable(&rule.owner_field))
                .map(|owner| {
                    let mut posted = serde_json::Map::new();
                    posted.insert(rule.owner_field.clone(), owner.into());
                    serde_json::Value::Object(posted)
                });
            let Some(owner) =
                rule.item_owner(posted.as_ref(), existing.as_ref().map(|item| &item.fields))
            else {
                return Vec::new();
            };
            vocabularies
                .into_iter()
                .filter(|v| rule.admits(&owner, v.owner()))
                .map(|v| v.id)
                .collect()
        }
        None => vocabularies
            .into_iter()
            .filter(|v| v.owner().is_none())
            .map(|v| v.id)
            .collect(),
    };

    let page_size = usize::try_from(limit).unwrap_or(0);
    match state
        .categories()
        .search_tags(&vocabularies, query, page_size)
        .await
    {
        Ok(terms) => terms
            .into_iter()
            .map(|t| serde_json::json!({ "id": t.id, "title": t.label }))
            .collect(),
        Err(e) => {
            tracing::warn!(error = %e, "term autocomplete failed");
            Vec::new()
        }
    }
}

// -------------------------------------------------------------------------
// Media browse endpoint
// -------------------------------------------------------------------------

/// A single media file in browse results.
#[derive(Debug, Serialize)]
struct MediaItem {
    /// File UUID.
    id: String,
    /// Original filename.
    filename: String,
    /// MIME type (e.g. `image/jpeg`).
    mime_type: String,
    /// File size in bytes.
    size: i64,
    /// Public URL to serve/download the file.
    url: String,
    /// Thumbnail URL for images, `None` for non-image files.
    thumbnail_url: Option<String>,
    /// Upload timestamp (Unix epoch).
    created: i64,
    /// The media item that owns the file, when one does.
    media_id: Option<Uuid>,
    /// That media item's type.
    #[serde(rename = "type")]
    media_type: Option<String>,
    /// What the media item says its picture shows: its words, `""` when it
    /// is marked decorative, `null` when nobody has said or the viewer may
    /// not read it.
    alt: Option<String>,
    /// Whether the media item is marked decorative, for a viewer who may
    /// read it.
    decorative: bool,
}

/// Autocomplete endpoint for CategoryReference fields: the tag picker.
///
/// `GET /api/v1/tags/autocomplete?category=topics&q=ru&limit=10`
///
/// The tag picker of a `CategoryReference` field: `[{"id": "uuid", "title":
/// "..."}]` for the tags of `category` whose label starts with `q`, ignoring
/// case, by label, from the category's cached tag list
/// ([`CategoryService::search_tags`](crate::gather::CategoryService::search_tags)).
/// Answers as the viewer, by the rule every category read applies
/// ([`owned_vocabulary::visible_category`](crate::content::owned_vocabulary::visible_category)):
/// a site-wide category's tags are public, as `/api/category/{id}/tags` shows
/// them; an owner's category the viewer may not read answers `[]`, the same as
/// a category that does not exist.
async fn autocomplete_tags(
    State(state): State<AppState>,
    session: Session,
    Query(params): Query<HashMap<String, String>>,
) -> impl IntoResponse {
    let category = params.get("category").map(|v| v.trim()).unwrap_or("");
    let query = params.get("q").map(String::as_str).unwrap_or("");
    let limit = params
        .get("limit")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(10)
        .clamp(1, 50);
    if category.is_empty() || query.trim().is_empty() {
        return Json(serde_json::json!([]));
    }

    let viewer = crate::routes::item::get_user_context(&session, &state).await;
    let found =
        match crate::content::owned_vocabulary::visible_category(&state, &viewer, category).await {
            Ok(Some(category)) => {
                state
                    .categories()
                    .search_tags(&[category.id], query, limit)
                    .await
            }
            Ok(None) => Ok(Vec::new()),
            Err(e) => Err(e),
        };
    match found {
        Ok(tags) => Json(serde_json::Value::Array(
            tags.into_iter()
                .map(|t| serde_json::json!({ "id": t.id, "title": t.label }))
                .collect(),
        )),
        Err(e) => {
            tracing::warn!(error = %e, "tag autocomplete failed");
            Json(serde_json::json!([]))
        }
    }
}
/// Browse the media library with filtering, search, and a cursor.
///
/// `GET /api/v1/media/browse?per_page=24&type=image&q=logo&sort=newest&after=<next>`
///
/// Query parameters:
/// - `per_page` — the page's size (default 24, max 100)
/// - `after` — the `next` of the page before; absent for the first page
/// - `page` — only `1`; a higher page answers 400, as does an `offset`
///   above 0: the list is read by cursor (BG15 part 8)
/// - `type` — MIME type prefix filter: `image`, `document`, or `all` (default)
/// - `q` — case-insensitive filename search
/// - `sort` — `newest` (default), `oldest`, `name`, `size`
///
/// Each entry is a file, as before (`id` is the file's, `url` its address),
/// with what the media item that owns it says: `media_id`, `type`, `alt` and
/// `decorative`, all four only where the viewer may view that media item and
/// the last two only where they may read those fields.
/// Beside `data`, `total`, `page` and `per_page`, `next` is the cursor of the
/// page after, `null` on the last.
async fn browse_media(
    State(state): State<AppState>,
    session: Session,
    Query(params): Query<HashMap<String, String>>,
    Query(paging): Query<PageParams>,
) -> impl IntoResponse {
    // Require authentication. The rule below is decided for the user the
    // gate let in, not for a second lookup of the session.
    let user = match crate::routes::helpers::require_login_json(&state, &session).await {
        Ok(user) => user,
        Err(refusal) => return refusal.into_response(),
    };
    let bad = |message: &str| {
        crate::error::AppError::with_status(StatusCode::BAD_REQUEST, message).into_response()
    };
    if paging.page.is_some_and(|page| page > 1) || paging.offset.is_some_and(|offset| offset > 0) {
        return bad("The media list is read by cursor: follow `next` with `after`.");
    }
    let sort = BrowseSort::of_word(params.get("sort").map(String::as_str).unwrap_or("newest"));
    let after = match params.get("after").filter(|token| !token.is_empty()) {
        None => None,
        Some(token) => match BrowseCursor::parse(sort, token) {
            Some(cursor) => Some(cursor),
            None => return bad("`after` names no place in this sort."),
        },
    };

    // File administrators browse every file, as on the admin file screens;
    // everyone else sees their own uploads and the files an item they may
    // view references, on the stages the request reads (B437). A holder of
    // `access media overview`, `edit any media` or `administer media` sees
    // every media item's file, published or not (`MediaViewer`).
    let viewer = crate::routes::helpers::user_context_for(&state, &user).await;
    let scope = if crate::file::administers_files(&viewer) {
        MediaScope::All
    } else {
        let stages = crate::routes::helpers::read_stages(
            &state,
            &viewer,
            crate::routes::helpers::session_stage(&session).await,
        )
        .await;
        MediaScope::VisibleTo(state.items().media_viewer(&viewer, &stages).await)
    };

    // `page` is 1, so the window's offset is 0.
    let window = PageParams {
        page: None,
        offset: None,
        ..paging
    }
    .window(24, 100);
    let search = params.get("q").map(String::as_str);

    // Map the `type` parameter to a MIME prefix
    let mime_prefix: Option<&str> = match params.get("type").map(String::as_str) {
        Some("image") => Some("image/"),
        Some("document") => Some("application/"),
        _ => None,
    };
    let failed = |e: anyhow::Error, what: &str| {
        tracing::error!(error = %format!("{e:#}"), "{what}");
        crate::error::AppError::with_status(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to browse media",
        )
        .into_response()
    };

    let total = match state
        .files()
        .count_filtered_media(Some(FileStatus::Permanent), mime_prefix, search, &scope)
        .await
    {
        Ok(t) => t,
        Err(e) => return failed(e, "failed to count media"),
    };

    let (files, next) = match state
        .files()
        .browse_media(
            Some(FileStatus::Permanent),
            mime_prefix,
            search,
            &scope,
            sort,
            after.as_ref(),
            window.per_page,
        )
        .await
    {
        Ok(found) => found,
        Err(e) => return failed(e, "failed to list media"),
    };

    // A file a viewer may browse can belong to a media item they may not
    // view: a file administrator sees every file, and a file an item uses
    // is not its media item. Who does not see every media item learns of
    // the media item only where the media rule lets them view it.
    let files = if crate::access::media::sees_all_media(&crate::access::ViewerFacts::of(&viewer)) {
        files
    } else {
        let ids: Vec<Uuid> = files.iter().filter_map(|f| f.media_id).collect();
        let owners = match crate::models::Item::find_by_ids(state.db(), &ids).await {
            Ok(owners) => owners,
            Err(e) => return failed(e, "failed to load the media items of browsed files"),
        };
        let mut viewable = std::collections::HashSet::new();
        for owner in &owners {
            match state.items().check_access(owner, "view", &viewer).await {
                Ok(true) => {
                    viewable.insert(owner.id);
                }
                Ok(false) => {}
                Err(e) => return failed(e, "failed to decide a browsed file's media item"),
            }
        }
        files
            .into_iter()
            .map(|mut browsed| {
                if browsed.media_id.is_some_and(|id| !viewable.contains(&id)) {
                    browsed.media_id = None;
                    browsed.media_type = None;
                    browsed.alt = None;
                    browsed.decorative = false;
                }
                browsed
            })
            .collect()
    };

    // What a media item says its picture shows comes from fields its type
    // may keep from some viewers.
    let mut names: Vec<String> = crate::content::media::ALT_FIELDS
        .iter()
        .map(|name| (*name).to_string())
        .collect();
    names.push(crate::content::media::DECORATIVE_FIELD.to_string());
    let asked: Vec<(Uuid, String, Vec<String>)> = files
        .iter()
        .filter_map(|f| Some((f.media_id?, f.media_type.clone()?, names.clone())))
        .collect();
    let decisions = state
        .items()
        .field_access_decisions_page(&viewer, &asked, "view", &Default::default())
        .await;
    let readable: HashMap<Uuid, bool> = asked
        .iter()
        .zip(&decisions)
        .map(|((id, _, names), may)| {
            (
                *id,
                names
                    .iter()
                    .all(|name| may.get(name).copied().unwrap_or(false)),
            )
        })
        .collect();

    let storage = state.files().storage();
    let items: Vec<MediaItem> = files
        .into_iter()
        .map(|browsed| {
            let f = &browsed.file;
            let url = storage.public_url(&f.uri);
            // The versioned address: an edit to the style changes it.
            let thumbnail_url = if f.filemime.starts_with("image/") {
                crate::services::image_style::derivative_url(
                    "thumbnail",
                    f.uri.strip_prefix("local://").unwrap_or(&f.uri),
                )
            } else {
                None
            };
            let shown = browsed
                .media_id
                .and_then(|id| readable.get(&id).copied())
                .unwrap_or(false);
            MediaItem {
                id: f.id.to_string(),
                filename: f.filename.clone(),
                mime_type: f.filemime.clone(),
                size: f.filesize,
                url,
                thumbnail_url,
                created: f.created,
                media_id: browsed.media_id,
                media_type: browsed.media_type.clone(),
                alt: browsed.alt.clone().filter(|_| shown),
                decorative: shown && browsed.decorative,
            }
        })
        .collect();

    Json(BrowsePage {
        page: Page::new(items, u64::try_from(total).unwrap_or(0), window),
        next: next.map(|cursor| cursor.token()),
    })
    .into_response()
}

/// A page of the browse API: [`Page`]'s keys, and the cursor of the next.
#[derive(Debug, Serialize)]
struct BrowsePage {
    #[serde(flatten)]
    page: Page<MediaItem>,
    /// The `after` of the page after this one; `null` on the last.
    next: Option<String>,
}

// -------------------------------------------------------------------------
// Page builder component registry
// -------------------------------------------------------------------------

/// GET /api/v1/page-builder/components — list available page builder components.
///
/// Returns the component registry for the Puck editor to initialize with: the
/// standard components and those of the plugins enabled at startup, in the
/// editor's order, each with its fields (type, label, limits, options,
/// defaults), zones, variant classes and stylesheets.
///
/// Beside `data`, `root_fields` lists the page root fields the enabled
/// plugins declare (`components/<name>.root.toml`), in the same field format
/// plus each one's `source`: the editor's page settings form, after the
/// built in title.
///
/// Requires `use page builder`: the list is the editor's, and only a viewer
/// who may compose a layout gets the editor.
async fn list_page_builder_components(
    State(state): State<AppState>,
    session: Session,
) -> axum::response::Response {
    let viewer = crate::routes::item::get_user_context(&session, &state).await;
    if let Some(refusal) = layout_refusal(&viewer) {
        return refusal.into_response();
    }
    let mut answer = state.page_builder_components().api_response();
    if let Some(obj) = answer.as_object_mut() {
        obj.insert("lenses".into(), reference_lens_choices());
        let mut types: Vec<serde_json::Value> = state
            .content_types()
            .list()
            .into_iter()
            .map(|t| serde_json::json!({ "value": t.machine_name, "label": t.label }))
            .collect();
        types.sort_by(|a, b| a["label"].as_str().cmp(&b["label"].as_str()));
        obj.insert("item_types".into(), serde_json::Value::Array(types));
    }
    Json(answer).into_response()
}

/// The lenses an editor may draw a referenced item through, each with its
/// label in the viewer's language: the kernel's lenses a card or a list
/// cell is drawn with, then every other the site draws with, by name.
fn reference_lens_choices() -> serde_json::Value {
    use crate::display::lens;
    let kernel = [
        (lens::CARD, "Card"),
        (lens::SUMMARY, "Summary"),
        (lens::COMPACT, "Compact"),
        (lens::HERO, "Hero"),
        (lens::EMBED, "Embed"),
    ];
    let mut out: Vec<serde_json::Value> = kernel
        .iter()
        .map(|(value, label)| {
            serde_json::json!({ "value": value, "label": crate::i18n::text(label, &[]) })
        })
        .collect();
    for name in lens::offered_lens_names() {
        if lens::KERNEL_LENSES.contains(&name.as_str()) {
            continue;
        }
        let mut label = name.replace('_', " ");
        if let Some(first) = label.get(..1) {
            label = first.to_uppercase() + &label[1..];
        }
        out.push(serde_json::json!({ "value": name, "label": label }));
    }
    serde_json::Value::Array(out)
}

/// The refusal for a viewer who may not compose layouts, decided from the
/// permissions already loaded for the request: `401` for nobody signed in,
/// `403` for someone who may not. An anonymous role granted
/// `use page builder` is admitted, as the item form admits it.
fn layout_refusal(viewer: &crate::tap::UserContext) -> Option<crate::error::AppError> {
    if crate::content::page_builder::may_edit_layout(viewer) {
        None
    } else {
        Some(crate::routes::helpers::refusal_for(
            viewer,
            format!(
                "Permission required: {}",
                crate::content::page_builder::USE_PAGE_BUILDER
            ),
        ))
    }
}

/// The most components one preview request renders.
pub const MAX_PREVIEW_COMPONENTS: usize = 50;

/// Body of `POST /api/v1/page-builder/preview`: one component, or a batch.
#[derive(Debug, serde::Deserialize)]
#[serde(untagged)]
enum PreviewRequest {
    /// `{ "components": [ ... ] }`, at most [`MAX_PREVIEW_COMPONENTS`],
    /// answered `{ "results": [ ... ] }` in the same order.
    Batch {
        /// Each as a page stores it: `{ type, props, zones? }`.
        components: Vec<serde_json::Value>,
    },
    /// `{ "component": { type, props, zones? } }`, answered with one result.
    One {
        /// One component as a page stores it.
        component: serde_json::Value,
    },
}

/// `component` as a page of one, or `None` when it is not a component (the
/// render that follows refuses it with the reason).
fn parse_preview_page(
    component: serde_json::Value,
) -> Option<crate::content::page_builder::PuckPage> {
    serde_json::from_value(serde_json::json!({ "root": {}, "content": [component] })).ok()
}

/// POST /api/v1/page-builder/preview — render components as a page would.
///
/// The editor's canvas shows every component with this HTML, so the canvas
/// is what the page will be: the same template, the same normalization, the
/// same sanitizer, the references resolved as the signed-in editor sees them,
/// and a component that cannot be drawn shown as the placeholder the page
/// shows an editor. Each answer also carries the component's stylesheets and
/// validation errors, so the editor can show them before a save refuses them.
///
/// The body is one component (`{ "component": ... }`, answered `{ html,
/// stylesheets, scripts, errors }`, drawn whole, zones and their children
/// included, as it always was) or the canvas's batch (`{ "components": [...]
/// }`, at most 50, answered `{ "results": [ { html, stylesheets, scripts,
/// errors } ] }` in order). In a batch a component's zones are drawn as empty
/// `pb-zone-slot` divs, one per zone it holds, for the canvas to mount its
/// drop zones in; their children are previewed on their own. Each batched
/// component's references are resolved as they would be were it sent alone,
/// at most 20 a component as on a page, and each reference (a gather with
/// its row limit) at most once a request.
///
/// A live block is drawn in the language of this request, which the editor
/// sends to the address under its own page's language prefix.
///
/// Requires `use page builder`. It takes no CSRF token: it changes nothing,
/// and CSRF tokens are single use, so checking one would spend the token the
/// item form it sits in is about to post (the editor reads the page's token).
/// A cross-site page cannot use it either: the body must be
/// `application/json`, which a plain form cannot send, and the answer is not
/// readable across origins.
async fn preview_page_builder_component(
    State(state): State<AppState>,
    session: Session,
    Extension(language): Extension<ResolvedLanguage>,
    Json(request): Json<PreviewRequest>,
) -> axum::response::Response {
    let viewer = crate::routes::item::get_user_context(&session, &state).await;
    if let Some(refusal) = layout_refusal(&viewer) {
        return refusal.into_response();
    }
    let (components, batch) = match request {
        PreviewRequest::Batch { components } => (components, true),
        PreviewRequest::One { component } => (vec![component], false),
    };
    if components.len() > MAX_PREVIEW_COMPONENTS {
        return crate::error::AppError::bad_request(format!(
            "at most {MAX_PREVIEW_COMPONENTS} components may be previewed at once"
        ))
        .into_response();
    }
    // Each component's references as it would have them alone; one cache
    // for the request, so a reference several hold is resolved once.
    let mut cache = crate::routes::helpers::ReferenceCache::default();
    let mut references = Vec::with_capacity(components.len());
    let mut pages = Vec::with_capacity(components.len());
    for component in &components {
        let mut resolved_from = component.clone();
        // In a batch the zones are the canvas's slots: their children are
        // previewed on their own, so their references are not this one's.
        if batch && let Some(obj) = resolved_from.as_object_mut() {
            obj.remove("zones");
        }
        let page = parse_preview_page(resolved_from).unwrap_or_default();
        references.push(
            crate::routes::helpers::resolve_page_references_cached(
                &state, &viewer, &page, &mut cache,
            )
            .await,
        );
        pages.push(page);
    }
    // The batch's live blocks together, so it calls each plugin once.
    let mut sources: Vec<_> = pages
        .iter()
        .zip(&mut references)
        .map(|(page, references)| super::live_blocks::LiveSource { page, references })
        .collect();
    super::live_blocks::draw(
        &state,
        &viewer,
        &language.0,
        None,
        super::live_blocks::LiveMode::Canvas,
        &mut sources,
    )
    .await;
    // The addresses the public page links, version included, so the canvas
    // holds one link for a sheet both name.
    let addressed = |list: &[String]| -> Vec<String> {
        list.iter()
            .map(|address| state.theme().asset_address(address))
            .collect()
    };
    let mut results = Vec::with_capacity(components.len());
    for (component, references) in components.into_iter().zip(&references) {
        let page = serde_json::json!({ "root": {}, "content": [component] });
        let errors = state.page_builder_components().validate_page(&page);
        match crate::routes::helpers::render_page_builder_with(
            &state, &viewer, &page, references, batch,
        ) {
            Ok(rendered) => results.push(serde_json::json!({
                "html": rendered.html,
                "stylesheets": addressed(&rendered.stylesheets),
                "scripts": addressed(&rendered.scripts),
                "errors": errors,
            })),
            Err(e) => {
                return crate::error::AppError::bad_request(format!("{e:#}")).into_response();
            }
        }
    }
    if batch {
        Json(serde_json::json!({ "results": results })).into_response()
    } else {
        Json(results.pop().unwrap_or_default()).into_response()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use std::collections::BTreeSet;

    /// Every JSON route the kernel serves is listed in the OpenAPI document.
    ///
    /// The document is built from [`super::kernel_api`], the same declarations
    /// the router is built from, so a route registered through them cannot be
    /// missing from it. What could still be missing is a route registered some
    /// other way. So: no file under `src/routes` registers an `/api` path with
    /// `.route(`, and every `api()` a route module declares is merged into
    /// [`super::kernel_api`].
    #[test]
    fn every_served_api_route_is_listed() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/routes");
        let kernel_api = std::fs::read_to_string(dir.join("api_v1.rs")).unwrap();
        let mut bypassing = Vec::new();
        let mut unmerged = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_stem().unwrap().to_str().unwrap().to_string();
            let text = std::fs::read_to_string(&path).unwrap();
            let compact: String = text.chars().filter(|c| !c.is_whitespace()).collect();
            if compact.contains(".route(\"/api") {
                bypassing.push(name.clone());
            }
            if name == "api_v1" {
                continue; // this test's own text names the declarations
            }
            for (decl, call) in [
                ("pub fn api() -> super::api::ApiRoutes", "api()"),
                (
                    "pub fn block_editor_api(upload_body_limit: usize) -> super::api::ApiRoutes",
                    "block_editor_api(upload_body_limit)",
                ),
            ] {
                if text.contains(decl) && !kernel_api.contains(&format!("super::{name}::{call}")) {
                    unmerged.push(format!("{name}::{call}"));
                }
            }
        }
        assert!(
            bypassing.is_empty(),
            "declare /api routes through ApiRoutes, not .route(): {bypassing:?}"
        );
        assert!(
            unmerged.is_empty(),
            "merge these into kernel_api(): {unmerged:?}"
        );
    }

    /// Each method and path is declared once and every route is under
    /// `/api/v1`: the unversioned aliases are gone.
    #[test]
    fn the_document_lists_each_route_once_under_the_prefix() {
        let docs = super::kernel_api().docs();
        let mut seen = BTreeSet::new();
        for doc in &docs {
            assert!(
                seen.insert((doc.method.clone(), doc.path.clone())),
                "declared twice: {} {}",
                doc.method,
                doc.path
            );
            assert!(!doc.deprecated, "{} is deprecated", doc.path);
            assert!(doc.path.starts_with("/api/v1/"), "{}", doc.path);
        }
        assert!(seen.contains(&("GET".to_string(), "/api/v1/search".to_string())));
        assert!(!seen.contains(&("GET".to_string(), "/api/search".to_string())));
    }
}
