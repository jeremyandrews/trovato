//! Gather query API routes.
//!
//! REST endpoints for executing gather queries.

use crate::gather::{
    ExposedWidget, FilterValue, GatherDenied, GatherQuery, OptionValues, QueryContext,
    QueryDefinition, QueryDisplay, authorize_gather,
};
use crate::middleware::language::ResolvedLanguage;
use crate::models::TagWithDepth;
use crate::models::stage::LIVE_STAGE_ID;
use crate::pagination::{Page, PageParams};
use crate::routes::routing::get;
use crate::state::AppState;
use crate::tap::UserContext;
use axum::{
    Extension, Router,
    extract::{Path, Query, State},
    http::StatusCode,
    response::{Html, IntoResponse, Json, Response},
};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use tower_sessions::Session;
use uuid::Uuid;

use super::helpers::{html_escape as escape_html, require_permission_json};
use crate::error::AppError;
use crate::gather::page_size;

/// The language a gather runs in for a page in `language`: `Some` when the
/// translation overlay applies, `None` when it does not.
///
/// The overlay applies only where the content translation plugin is on, as on
/// an item's own page, and only in a language other than the site default.
pub fn query_language(state: &AppState, language: &str) -> Option<String> {
    overlay_language(
        language,
        &state.default_language(),
        state.is_plugin_enabled(TRANSLATION_PLUGIN),
    )
}

/// The plugin that turns translations on.
const TRANSLATION_PLUGIN: &str = crate::plugin::names::CONTENT_TRANSLATION;

/// [`query_language`] without the state it reads.
fn overlay_language(language: &str, default: &str, translation_enabled: bool) -> Option<String> {
    (translation_enabled && language != default).then(|| language.to_string())
}

/// Create the gather router.
pub fn router() -> Router<AppState> {
    Router::new().route("/gather/{query_id}", get(render_query_html))
}

/// The gather JSON API, under `/api/v1` ([`super::api`]).
pub fn api() -> super::api::ApiRoutes {
    use super::api::doc;
    super::api::ApiRoutes::new("gather")
        .get(
            "/queries",
            list_queries,
            doc("List the gathers the caller may run").paged(100, 500),
        )
        .get(
            "/query/{query_id}",
            get_query,
            doc("Get a gather's definition"),
        )
        .get(
            "/query/{query_id}/execute",
            execute_query,
            doc("Run a gather")
                .query("page", "Page number, from 1; the gather sets the page size")
                .query("stage", "Stage UUID, for a holder of `use stages`")
                .describe("Other query parameters are the gather's exposed filters."),
        )
        .post(
            "/gather/query",
            execute_adhoc_query,
            doc("Run an unsaved gather definition (`administer site`)"),
        )
}

// -------------------------------------------------------------------------
// Response types
// -------------------------------------------------------------------------

#[derive(Serialize)]
struct QuerySummary {
    query_id: String,
    label: String,
    description: Option<String>,
    plugin: String,
    /// The arguments the gather declares (its filters' URL argument
    /// names), which a page builder gather reference may give it; left out
    /// when it declares none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    arguments: Vec<String>,
}

#[derive(Serialize)]
struct QueryResponse {
    query_id: String,
    label: String,
    description: Option<String>,
    definition: QueryDefinition,
    display: QueryDisplay,
    plugin: String,
    created: i64,
    changed: i64,
    /// The arguments the gather declares, as [`QuerySummary::arguments`]:
    /// what the page builder editor offers for a gather it did not find in
    /// the listed window.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    arguments: Vec<String>,
}

/// A gather's page of results: the API's one list shape, and, for an access
/// checked gather, what its scan learned about paging (B399). The extra
/// fields are left out when they say nothing new, so a plain gather answers
/// in the bare [`Page`] shape.
#[derive(Debug, Serialize)]
struct GatherPage {
    #[serde(flatten)]
    page: Page<serde_json::Value>,
    /// `total` is only what the access scan counted before its cap: the
    /// list may hold more.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    total_is_lower_bound: bool,
    /// The access scan reached its cap before it filled this page.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    access_capped: bool,
    /// The page to ask for next, when `page + 1` with no more is not it: a
    /// total that is a lower bound cannot say whether there is one, and a
    /// page past the scan cap is reached through its `page_at`.
    #[serde(skip_serializing_if = "Option::is_none")]
    next: Option<NextPage>,
    /// The page before this one, for a page read by cursor (a tag page,
    /// BG11 part 7), which has no page number to step back from.
    #[serde(skip_serializing_if = "Option::is_none")]
    previous: Option<NextPage>,
}

/// Where a client reads on from (B399): `?page=` and, when set, `?page_at=`.
#[derive(Debug, Serialize, PartialEq)]
struct NextPage {
    page: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    page_at: Option<String>,
}

fn result_page(result: crate::gather::types::GatherResult) -> GatherPage {
    // A page read by cursor: its links are where it reads on from, and its
    // `total` only the rows shown.
    let cursor_link = |token: &Option<String>| {
        token.clone().map(|t| NextPage {
            page: 1,
            page_at: Some(t),
        })
    };
    let previous = result.cursor.as_ref().and_then(|c| cursor_link(&c.prev));
    let next = if let Some(cursor) = &result.cursor {
        cursor_link(&cursor.next)
    } else if result.has_next {
        match &result.retry_at {
            Some(token) => Some(NextPage {
                page: result.page,
                page_at: Some(token.clone()),
            }),
            None => {
                let page = result.page.saturating_add(1);
                let page_at = result.page_at.get(&page).cloned();
                (result.total_is_lower_bound || page_at.is_some())
                    .then_some(NextPage { page, page_at })
            }
        }
    } else {
        None
    };
    GatherPage {
        total_is_lower_bound: result.total_is_lower_bound,
        access_capped: result.access_capped,
        next,
        previous,
        page: Page {
            data: result.items,
            total: result.total,
            page: i64::from(result.page),
            per_page: i64::from(result.per_page),
        },
    }
}

// -------------------------------------------------------------------------
// Request types
// -------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct ExecuteParams {
    #[serde(default = "default_page")]
    page: u32,
    /// `?stage=`: honoured only for a holder of `use stages`
    /// ([`crate::routes::helpers::read_stages`]); absent, the session's
    /// active stage is used for them.
    #[serde(default)]
    stage: String,
    /// `?page_at=`: where an access checked gather counts this page from,
    /// as the pager link that led here wrote it (B399,
    /// [`crate::gather::QueryContext::page_at`]).
    #[serde(default)]
    page_at: Option<String>,
    /// Exposed filter values as JSON-encoded strings
    #[serde(flatten)]
    filters: HashMap<String, String>,
    /// Feeds of this gather narrowed to the arguments the page was reached
    /// with, advertised in its head beside the site-wide ones. Set by a gather
    /// route ([`crate::routes::feed::argument_feed_links`]), never from the
    /// request.
    #[serde(skip)]
    feeds: Vec<crate::routes::feed::FeedLink>,
    /// Where pager links and the filter form point, when that is not the
    /// `base_path` the page is rendered at: the alias a visitor reached a
    /// gather with no `canonical_url` by. Never from the request.
    #[serde(skip)]
    link_base: Option<String>,
    /// The term a term page is about (`id`, `label`, `slug`, `description`),
    /// set by a gather route whose path names a tag. The page is titled by it
    /// and its templates read it as `term`. Never from the request.
    #[serde(skip)]
    term: Option<serde_json::Value>,
    /// The arguments of the gather route the page was reached by: its path
    /// segments by name, and the gather arguments they map to. Put in the
    /// page context as `route_args`, for a gather tile set to take them
    /// (`TileRenderContext::route_args`). Never from the request.
    #[serde(skip)]
    route_args: Option<HashMap<String, String>>,
}

impl ExecuteParams {
    /// Create params directly (used by gather route aliases that render inline).
    ///
    /// `page` is clamped to a minimum of 1. `stage` is parsed downstream with
    /// a fallback to `LIVE_STAGE_ID` if invalid.
    /// A `page_at` among `filters` is taken out of them, as the request
    /// extractor would.
    pub fn new(page: u32, stage: String, mut filters: HashMap<String, String>) -> Self {
        let page_at = filters.remove("page_at");
        Self {
            page: page.max(1),
            stage,
            page_at,
            filters,
            feeds: Vec::new(),
            link_base: None,
            term: None,
            route_args: None,
        }
    }

    /// The page was reached by a gather route with these arguments (see
    /// `route_args`).
    pub fn with_route_args(mut self, args: HashMap<String, String>) -> Self {
        self.route_args = Some(args);
        self
    }

    /// The page is about this term: titled by its label (see `term`).
    pub fn with_term(mut self, term: Option<&crate::models::Tag>) -> Self {
        self.term = term.map(|tag| {
            serde_json::json!({
                "id": tag.id,
                "label": tag.label,
                "slug": tag.slug,
                "description": tag.description,
            })
        });
        self
    }

    /// Advertise these argument feeds on the rendered page.
    pub fn with_feeds(mut self, feeds: Vec<crate::routes::feed::FeedLink>) -> Self {
        self.feeds = feeds;
        self
    }

    /// Point pager links and the filter form at `path` (see `link_base`).
    pub fn with_link_base(mut self, path: Option<String>) -> Self {
        self.link_base = path;
        self
    }
}

/// `?page=` as the request gave it, before any default: whether it was given
/// at all decides the page of a zero-based pager.
#[derive(Deserialize)]
struct RawPage {
    page: Option<String>,
}

/// The 1-based page a request's `?page=` names in a listing with this pager.
///
/// Counted from 1, as Trovato always has (`?page=2` is the second page), or,
/// for a gather that replaces a Drupal listing ([`crate::gather::types::PagerConfig::zero_based`]),
/// from 0 as Drupal did (`?page=1` is the second page). Absent or unreadable,
/// it is the first page.
pub(crate) fn requested_page(pager: &crate::gather::types::PagerConfig, raw: Option<&str>) -> u32 {
    let given = raw.and_then(|v| v.trim().parse::<u32>().ok());
    if pager.zero_based {
        given.map_or(1, |n| n.saturating_add(1))
    } else {
        given.unwrap_or(1).max(1)
    }
}

/// The address of page `page` (1-based) of a listing whose links start with
/// `prefix` (from [`build_page_url_prefix`], ending in `?` or `&`).
///
/// Counted from 1 this is `prefix` + `page=N`, exactly what Trovato has always
/// published. Zero-based, it is the Drupal address: the first page carries no
/// `?page=`, page N is `page=N-1`.
fn page_href(prefix: &str, page: u32, zero_based: bool) -> String {
    if !zero_based {
        return format!("{prefix}page={page}");
    }
    if page <= 1 {
        prefix.trim_end_matches(['?', '&']).to_string()
    } else {
        format!("{prefix}page={}", page - 1)
    }
}

/// The address of page `page` of `result`'s listing: [`page_href`], with the
/// `page_at` the access pass gave that page when it gave one (B399), so the
/// page is counted from where this one learned it starts.
fn result_page_href(
    prefix: &str,
    result: &crate::gather::GatherResult,
    page: u32,
    zero_based: bool,
) -> String {
    let href = page_href(prefix, page, zero_based);
    match result.page_at.get(&page) {
        Some(token) if page > 1 => with_page_at(&href, token),
        _ => href,
    }
}

/// `href` with `page_at=token` added to its query string, whether or not it
/// has one yet (a zero-based first page carries none).
fn with_page_at(href: &str, token: &str) -> String {
    let joiner = if href.contains('?') { '&' } else { '?' };
    format!("{href}{joiner}page_at={}", urlencoding::encode(token))
}

/// The address of `result`'s "next" link, when it has one: the next page,
/// or this page again counted on from where its scan stopped
/// ([`crate::gather::GatherResult::retry_at`]).
fn next_page_href(
    prefix: &str,
    result: &crate::gather::GatherResult,
    zero_based: bool,
) -> Option<String> {
    if !result.has_next {
        return None;
    }
    Some(match &result.retry_at {
        Some(token) => with_page_at(&page_href(prefix, result.page, zero_based), token),
        None => result_page_href(prefix, result, result.page.saturating_add(1), zero_based),
    })
}

/// The `pager` a gather template reads.
///
/// `pages` (numbers and `"..."`) and `page_url_prefix` are kept for templates
/// written against them; the URLs beside them (`links`, `first_url`,
/// `prev_url`, `next_url`, `last_url`) are the ones to link with, because only
/// they know whether the pager counts from 0, and where an access checked
/// gather counts a page past its scan cap from (`page_at`). When
/// `total_is_lower_bound` is set, `total_pages` counts only the pages seen
/// so far.
fn pager_context(
    prefix: &str,
    result: &crate::gather::GatherResult,
    zero_based: bool,
) -> serde_json::Value {
    // A page read by cursor (a tag page, BG11 part 7): "previous" and "next"
    // from where it is, no numbers and no total.
    if let Some(cursor) = &result.cursor {
        let first = page_href(prefix, 1, zero_based);
        let link = |token: &Option<String>| token.as_deref().map(|t| with_page_at(&first, t));
        return serde_json::json!({
            "current_page": 1,
            "total_pages": 1,
            "total_is_lower_bound": true,
            "by_cursor": true,
            "page_url_prefix": prefix,
            "pages": [],
            "links": [],
            "zero_based": zero_based,
            "first_url": first,
            "last_url": null,
            "prev_url": link(&cursor.prev),
            "next_url": link(&cursor.next),
        });
    }
    let current = result.page;
    let total = result.total_pages;
    // A count stopped at the access scan cap is a lower bound: the pager
    // lists only as far as it can link, the pages this one learned where to
    // count from, then an ellipsis, never a "last" page it cannot reach.
    let (listed_to, open_ended) = if result.total_is_lower_bound {
        let reachable = result
            .page_at
            .keys()
            .copied()
            .chain([current, current.saturating_add(u32::from(result.has_next))])
            .max()
            .unwrap_or(current);
        (reachable.min(total.max(current)), true)
    } else {
        (total, false)
    };
    let mut pages = compute_page_list(current, listed_to);
    if open_ended {
        pages.push(serde_json::json!("..."));
    }
    let total = listed_to;
    let links: Vec<serde_json::Value> = pages
        .iter()
        .map(|p| match p.as_u64().and_then(|n| u32::try_from(n).ok()) {
            Some(n) => serde_json::json!({
                "page": n,
                "url": result_page_href(prefix, result, n, zero_based),
                "current": n == current,
            }),
            None => serde_json::json!({ "page": "...", "ellipsis": true }),
        })
        .collect();
    serde_json::json!({
        "current_page": current,
        "total_pages": total,
        "total_is_lower_bound": result.total_is_lower_bound,
        "page_url_prefix": prefix,
        "pages": pages,
        "links": links,
        "zero_based": zero_based,
        "first_url": page_href(prefix, 1, zero_based),
        "last_url": result_page_href(prefix, result, total, zero_based),
        "prev_url": (current > 1).then(|| result_page_href(prefix, result, current - 1, zero_based)),
        "next_url": next_page_href(prefix, result, zero_based),
    })
}

/// Whether `result` has pages to link: more than one numbered page, or a
/// page read by cursor with a page before or after it.
fn shows_pager(result: &crate::gather::GatherResult) -> bool {
    result.total_pages > 1
        || result
            .cursor
            .as_ref()
            .is_some_and(|c| c.prev.is_some() || c.next.is_some())
}

fn default_page() -> u32 {
    1
}

fn default_stage() -> String {
    LIVE_STAGE_ID.to_string()
}

/// The stage a request names with `?stage=`, if it names one that parses.
fn requested_stage(stage: &str) -> Option<Uuid> {
    stage.parse::<Uuid>().ok()
}

#[derive(Deserialize)]
struct AdhocQueryRequest {
    definition: QueryDefinition,
    display: QueryDisplay,
    #[serde(default = "default_page")]
    page: u32,
    /// The `page_at` of the `next` a previous response gave (B399).
    #[serde(default)]
    page_at: Option<String>,
    #[serde(default = "default_stage")]
    stage: String,
    #[serde(default)]
    filters: HashMap<String, serde_json::Value>,
}

// -------------------------------------------------------------------------
// Access gate
// -------------------------------------------------------------------------

/// The refusal an HTML path gives a viewer who may not run a gather: the
/// access-denied page with the login form for an anonymous visitor, 403 for a signed-in one, exactly
/// as [`require_permission`](super::helpers::require_permission) answers.
pub fn gather_denied_html(denied: &GatherDenied) -> Response {
    match denied {
        GatherDenied::Anonymous { .. } => super::helpers::render_login_required(),
        GatherDenied::Forbidden { .. } => super::helpers::render_forbidden(&denied.to_string()),
    }
}

/// The refusal a JSON path gives a viewer who may not run a gather: 401 for
/// an anonymous caller, 403 for a signed-in one, exactly as
/// [`require_permission_json`] answers.
pub fn gather_denied_json(denied: &GatherDenied) -> Response {
    match denied {
        GatherDenied::Anonymous { .. } => AppError::unauthorized(denied.to_string()),
        GatherDenied::Forbidden { .. } => AppError::forbidden(denied.to_string()),
    }
    .into_response()
}

// -------------------------------------------------------------------------
// Handlers
// -------------------------------------------------------------------------

/// Every registered gather the viewer may run. A gather they may not run is
/// left out rather than listed and refused later.
async fn list_queries(
    State(state): State<AppState>,
    session: Session,
    Query(paging): Query<PageParams>,
) -> Result<Json<Page<QuerySummary>>, AppError> {
    let viewer = crate::routes::item::get_user_context(&session, &state).await;
    let queries = state.gather().list_queries();

    let summaries: Vec<QuerySummary> = queries
        .into_iter()
        .filter(|q| authorize_gather(&viewer, q).is_ok())
        .map(|q| QuerySummary {
            arguments: q.definition.declared_arguments().into_iter().collect(),
            query_id: q.query_id,
            label: q.label,
            description: q.description,
            plugin: q.plugin,
        })
        .collect();
    Ok(Json(Page::slice(summaries, paging.window(100, 500))))
}

async fn get_query(
    State(state): State<AppState>,
    session: Session,
    Path(query_id): Path<String>,
) -> Result<Response, AppError> {
    let query = state
        .gather()
        .get_query(&query_id)
        .ok_or_else(|| AppError::not_found_id("query", &query_id))?;
    let viewer = crate::routes::item::get_user_context(&session, &state).await;
    if let Err(denied) = authorize_gather(&viewer, &query) {
        return Ok(gather_denied_json(&denied));
    }

    Ok(Json(QueryResponse {
        arguments: query.definition.declared_arguments().into_iter().collect(),
        query_id: query.query_id,
        label: query.label,
        description: query.description,
        definition: query.definition,
        display: query.display,
        plugin: query.plugin,
        created: query.created,
        changed: query.changed,
    })
    .into_response())
}

async fn execute_query(
    State(state): State<AppState>,
    session: Session,
    Extension(resolved_lang): Extension<ResolvedLanguage>,
    Path(query_id): Path<String>,
    Query(params): Query<ExecuteParams>,
) -> Result<Response, AppError> {
    let viewer = crate::routes::item::get_user_context(&session, &state).await;
    // An unknown gather, or one not served on this host (a network wide one
    // on a site host), is a 404, as `GET /query/{id}` answers.
    let query = state
        .gather()
        .get_query(&query_id)
        .ok_or_else(|| AppError::not_found_id("query", &query_id))?;
    if let Err(denied) = authorize_gather(&viewer, &query) {
        return Ok(gather_denied_json(&denied));
    }
    let user_id = viewer.authenticated.then_some(viewer.id);
    let language = query_language(&state, &resolved_lang.0);
    let context = QueryContext {
        current_user_id: user_id,
        viewer: Some(viewer),
        url_args: params.filters.clone(),
        language,
        page_at: params.page_at.clone(),
        ..Default::default()
    };

    // Parse exposed filter values
    let exposed_filters = parse_filter_params(&params.filters);
    let requested = match requested_stage(&params.stage) {
        Some(stage) => Some(stage),
        None => crate::routes::helpers::session_stage(&session).await,
    };
    let stage_ids = match context.viewer.as_ref() {
        Some(viewer) => crate::routes::helpers::read_stages(&state, viewer, requested).await,
        None => vec![LIVE_STAGE_ID],
    };

    let result = state
        .gather()
        .execute_with_stages(
            &query_id,
            params.page,
            exposed_filters,
            &stage_ids,
            &context,
        )
        .await
        .map_err(|e| AppError::internal_ctx(e, "execute gather query"))?;

    Ok(Json(result_page(result)).into_response())
}

async fn execute_adhoc_query(
    State(state): State<AppState>,
    session: Session,
    Extension(resolved_lang): Extension<ResolvedLanguage>,
    Json(request): Json<AdhocQueryRequest>,
) -> Result<Response, AppError> {
    // An ad hoc gather runs a caller-built definition, so it takes the
    // permission that guards the gather builder screens whose preview calls it.
    if let Err(denied) = require_permission_json(&state, &session, "administer site").await {
        return Ok(denied.into_response());
    }

    let viewer = crate::routes::item::get_user_context(&session, &state).await;
    let user_id = viewer.authenticated.then_some(viewer.id);
    let language = query_language(&state, &resolved_lang.0);
    let context = QueryContext {
        current_user_id: user_id,
        viewer: Some(viewer),
        url_args: HashMap::new(),
        language,
        page_at: request.page_at.clone(),
        ..Default::default()
    };

    // Convert JSON filter values to FilterValue
    let exposed_filters: HashMap<String, FilterValue> = request
        .filters
        .into_iter()
        .filter_map(|(k, v)| json_to_filter_value(v).map(|fv| (k, fv)))
        .collect();

    // The builder's preview is a read like any other: another stage only for
    // a holder of `use stages`.
    let stage_ids = match context.viewer.as_ref() {
        Some(viewer) => {
            crate::routes::helpers::read_stages(&state, viewer, requested_stage(&request.stage))
                .await
        }
        None => vec![LIVE_STAGE_ID],
    };

    let result = state
        .gather()
        .execute_definition_with_stages(
            &request.definition,
            &request.display,
            request.page,
            exposed_filters,
            &stage_ids,
            &context,
        )
        .await
        .map_err(|e| AppError::internal_ctx(e, "execute adhoc gather query"))?;

    Ok(Json(result_page(result)).into_response())
}

async fn render_query_html(
    State(state): State<AppState>,
    session: Session,
    Extension(resolved_lang): Extension<ResolvedLanguage>,
    requested: Option<Extension<crate::middleware::RequestedPath>>,
    Path(query_id): Path<String>,
    Query(mut params): Query<ExecuteParams>,
    Query(raw_page): Query<RawPage>,
) -> Response {
    let query = state.gather().get_query(&query_id);
    if let Some(ref query) = query {
        params.page = requested_page(&query.display.pager, raw_page.page.as_deref());
    }
    // Use canonical_url from the query definition when available so that pager
    // links and filter form actions stay on the friendly URL (e.g. /conferences)
    // rather than /gather/{query_id}.
    let canonical = query.and_then(|q| q.display.canonical_url);
    let requested_path = requested.map(|Extension(r)| r.0);
    // Without one, they stay on the address the visitor used: a gather reached
    // at its alias `/blog` pages to `/blog?page=2`, not to
    // `/gather/blog_listing?page=2` (B160).
    if canonical.is_none() {
        params = params.with_link_base(requested_path.clone());
    }
    let base_path = canonical.unwrap_or_else(|| format!("/gather/{query_id}"));
    let language = query_language(&state, &resolved_lang.0);
    match crate::gather::boxed(|| {
        execute_and_render(
            &state,
            &session,
            &query_id,
            params,
            &base_path,
            language,
            requested_path.as_deref(),
        )
    })
    .await
    {
        Ok(html) => html.into_response(),
        Err(GatherPageError::Denied(denied)) => gather_denied_html(&denied),
        Err(GatherPageError::NotFound) => {
            AppError::with_status(StatusCode::NOT_FOUND, "query not found").into_response()
        }
        Err(GatherPageError::PastTheEnd) => super::helpers::render_not_found(),
        Err(GatherPageError::Failed(error)) => {
            AppError::with_status(StatusCode::INTERNAL_SERVER_ERROR, error).into_response()
        }
    }
}

/// Why [`execute_and_render`] did not produce a page.
#[derive(Debug)]
pub enum GatherPageError {
    /// No gather is registered under the id.
    NotFound,
    /// The viewer may not run the gather; see [`gather_denied_html`].
    Denied(GatherDenied),
    /// The query failed; the message says why.
    Failed(String),
    /// The page asked for is past the listing's last page: a `404`, because
    /// the page does not exist, and an empty `200` would be a soft 404 to a
    /// search engine (B160).
    PastTheEnd,
}

/// Execute a gather query and render it as an HTML page.
///
/// `base_path` controls the URL used for pager links and form actions.
/// `language` is an optional language code for translation overlay; when
/// `None`, queries return the original (default-language) content.
/// Execute a Gather query and return the structured result without rendering.
///
/// Used for JSON API responses (content negotiation), feeds and `gather_query`
/// tiles. `per_page`, when given, replaces the gather's own page size for this
/// run; a tile uses it to fetch only the rows it shows.
///
/// A viewer who may not run the gather gets an error that downcasts to
/// [`GatherDenied`], before the query runs; a caller that does not look for it
/// still fails closed.
///
/// `current_item`, when given (a `gather_query` tile rendered on an item
/// page — B186), is the item the page shows: its id and fields resolve
/// `ContextualValue::CurrentItem`/`CurrentItemField`, so the same tile
/// placed once can filter out, or filter by a field of, the item it is
/// rendered beside. `None` everywhere else (a feed, a route alias, the
/// gather's own page), where there is no single item in view.
pub async fn execute_query_only(
    state: &AppState,
    query_id: &str,
    params: ExecuteParams,
    language: Option<String>,
    viewer: UserContext,
    per_page: Option<u32>,
    current_item: Option<&crate::models::Item>,
) -> anyhow::Result<crate::gather::GatherResult> {
    let query = state
        .gather()
        .get_query(query_id)
        .ok_or_else(|| anyhow::anyhow!("query not found: {query_id}"))?;
    execute_gather_only(
        state,
        query,
        params,
        language,
        viewer,
        per_page,
        current_item,
    )
    .await
}

/// [`execute_query_only`] for a gather already in hand: a stored one, or a
/// copy shaped from it, as a feed fetches its gather without the field list
/// (`crate::routes::feed`). Authorized by what `query` itself requires.
pub async fn execute_gather_only(
    state: &AppState,
    query: crate::gather::types::GatherQuery,
    params: ExecuteParams,
    language: Option<String>,
    viewer: UserContext,
    per_page: Option<u32>,
    current_item: Option<&crate::models::Item>,
) -> anyhow::Result<crate::gather::GatherResult> {
    authorize_gather(&viewer, &query)?;
    let user_id = viewer.authenticated.then_some(viewer.id);
    let query_context = QueryContext {
        current_user_id: user_id,
        viewer: Some(viewer),
        url_args: params.filters.clone(),
        language,
        current_item_id: current_item.map(|item| item.id),
        current_item_fields: current_item.map(|item| item.fields.clone()),
        page_at: params.page_at.clone(),
        page_size_cap: None,
    };

    let exposed_filters = parse_filter_params(&params.filters);
    let stage_ids = match query_context.viewer.as_ref() {
        Some(viewer) => {
            crate::routes::helpers::read_stages(state, viewer, requested_stage(&params.stage)).await
        }
        None => vec![LIVE_STAGE_ID],
    };

    let mut display = query.display;
    if let Some(per_page) = per_page {
        display.items_per_page = Some(per_page);
    }
    state
        .gather()
        .execute_definition_with_stages(
            &query.definition,
            &display,
            params.page,
            exposed_filters,
            &stage_ids,
            &query_context,
        )
        .await
}

pub async fn execute_and_render(
    state: &AppState,
    session: &Session,
    query_id: &str,
    params: ExecuteParams,
    base_path: &str,
    language: Option<String>,
    requested_path: Option<&str>,
) -> Result<Html<String>, GatherPageError> {
    let viewer = crate::routes::item::get_user_context(session, state).await;
    let gather_query = state
        .gather()
        .get_query(query_id)
        .ok_or(GatherPageError::NotFound)?;
    // Before anything reads the gather's table, the widget preload included.
    authorize_gather(&viewer, &gather_query).map_err(GatherPageError::Denied)?;

    // The page sizes the gather offers the visitor, if any, and the rows a
    // page of this request shows. A gather that offers none reads nothing.
    let page_sizes = crate::gather::boxed(|| page_size_offer(state, &gather_query)).await;
    let per_page = page_sizes.as_ref().map(|offer| offer.rows(&params.filters));

    let user_id = viewer.authenticated.then_some(viewer.id);
    let query_context = QueryContext {
        current_user_id: user_id,
        viewer: Some(viewer),
        url_args: params.filters.clone(),
        language,
        page_at: params.page_at.clone(),
        page_size_cap: page_sizes.as_ref().map(page_size::Offer::cap),
        ..Default::default()
    };

    let exposed_filters = parse_filter_params(&without_choices(&gather_query, &params.filters));
    let requested = match requested_stage(&params.stage) {
        Some(stage) => Some(stage),
        None => crate::routes::helpers::session_stage(session).await,
    };
    let stage_ids = match query_context.viewer.as_ref() {
        Some(viewer) => crate::routes::helpers::read_stages(state, viewer, requested).await,
        None => vec![LIVE_STAGE_ID],
    };

    // Pre-fetch widget data before executing — borrows exposed_filters for faceted
    // scoping, then releases the borrow so execute() can take ownership.
    let preload = {
        let anonymous = UserContext::anonymous();
        let viewer = query_context.viewer.as_ref().unwrap_or(&anonymous);
        preload_widget_data(state, viewer, &gather_query, &exposed_filters, &stage_ids).await
    };

    // A gather with its own template (`gather/query--{id}.html`), or a
    // theme's template for its format when it names no spread, keeps
    // rendering it exactly as before spreads. Every other gather is drawn
    // through its spread (`crate::display::spread_render`), and fetched as
    // its rows are drawn.
    let mut legacy_suggestions = vec![format!("gather/query--{}.html", gather_query.query_id)];
    if gather_query.display.layout.spread.is_none() {
        legacy_suggestions.push(format!(
            "gather/query--{}.html",
            gather_query.display.format.as_str()
        ));
    }
    // A direct lookup, not `resolve_template`: that caches only a template
    // found, so the usual answer here (none) would miss its cache on every
    // request.
    let legacy_template = legacy_suggestions
        .into_iter()
        .find(|name| state.theme().has_template(name));
    let effective = crate::display::spread::effective(&gather_query);
    let fetched = if legacy_template.is_none() {
        crate::display::spread::fetched(&gather_query, &effective.row)
    } else {
        std::borrow::Cow::Borrowed(&gather_query)
    };

    let sort = chosen_sort(&gather_query, &params.filters);
    let result = crate::gather::boxed(|| {
        run_gather(
            state,
            &fetched,
            params.page,
            exposed_filters,
            &stage_ids,
            &query_context,
            sort.as_ref(),
            per_page,
        )
    })
    .await
    .map_err(|e| GatherPageError::Failed(e.to_string()))?;

    // A page past the last one does not exist. Not on the front page, whose
    // 404 would fall back to the stock front page instead.
    if result.page > 1
        && result.page > result.total_pages
        && !result.total_is_lower_bound
        && !super::front::is_front_page_request()
    {
        return Err(GatherPageError::PastTheEnd);
    }

    // Collect filter values for template context
    let mut filter_values: HashMap<String, String> = params
        .filters
        .iter()
        .filter(|(k, _)| !["page", "stage", EXPOSED_FILTER_SUBMIT].contains(&k.as_str()))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();

    // The page's links carry the size it shows, under the name the choice
    // has for this result, and nothing for a size it does not offer.
    if let (Some(offer), Some(rows)) = (&page_sizes, per_page) {
        filter_values.remove(page_size::PARAM);
        if let Some(value) = offer.value(rows, &result) {
            filter_values.insert(page_size::PARAM.to_string(), value);
        }
    }
    let filtered = is_filtered(&gather_query, &filter_values, params.route_args.as_ref());

    // Where pager links and the exposed filter form point. Served as the front
    // page, that is the front page (`/`, or `/{lang}`), so paging and
    // filtering stay on it rather than leaving for the gather's own address.
    let link_base = if super::front::is_front_page_request() {
        requested_path.unwrap_or("/")
    } else {
        params.link_base.as_deref().unwrap_or(base_path)
    };

    // The exposed filter form, through the form pipeline: a GET form, so
    // building it runs `tap_form_alter` and saves nothing.
    let size_choice = page_sizes
        .as_ref()
        .zip(per_page)
        .map(|(offer, rows)| (offer.options(&result, "All"), offer.selected(rows, &result)));
    let filter_form = match exposed_filter_form(
        &gather_query,
        &filter_values,
        link_base,
        &preload,
        size_choice,
    ) {
        Some(form) => {
            let anonymous = UserContext::anonymous();
            let viewer = query_context.viewer.as_ref().unwrap_or(&anonymous);
            super::admin_form::render_as(state, session, viewer, form, &[])
                .await
                .map_err(|_| {
                    GatherPageError::Failed("This page could not be displayed.".to_string())
                })?
        }
        None => String::new(),
    };

    let language = query_context
        .language
        .clone()
        .unwrap_or_else(|| state.default_language());
    let term = params.term.as_ref();
    let mut page_assets = crate::display::spread_render::Rendered::default();
    let mut tiles = None;
    let content_html = match legacy_template {
        Some(template) => {
            let post_list = legacy_post_list(
                state,
                &gather_query,
                &result,
                query_context.viewer.as_ref(),
                &language,
                &stage_ids,
            )
            .await;
            if let Some(post_list) = &post_list {
                page_assets.scripts.clone_from(&post_list.scripts);
            }
            render_gather_with_theme(
                state,
                &template,
                &gather_query,
                &result,
                &filter_values,
                link_base,
                &preload,
                &filter_form,
                term,
                post_list.as_ref().map(|p| p.html.as_str()),
                &language,
                filtered,
                page_sizes.is_some(),
            )
            .unwrap_or_else(|| {
                render_gather_content_html(
                    &gather_query,
                    &result,
                    &filter_values,
                    link_base,
                    &filter_form,
                    term,
                    &language,
                    filtered,
                )
            })
        }
        None => {
            let anonymous = UserContext::anonymous();
            let viewer = query_context.viewer.as_ref().unwrap_or(&anonymous);
            // The language the page's tiles are drawn in, as the page's own
            // context has it.
            let tile_language = query_context
                .language
                .clone()
                .or_else(crate::i18n::request_language)
                .unwrap_or_else(|| state.default_language());
            let sidebars = SidebarPage {
                session,
                viewer,
                path: base_path,
                requested_path: requested_path.unwrap_or(base_path),
                language: &tile_language,
                route_args: params.route_args.as_ref(),
            };
            let region =
                crate::gather::boxed(|| content_region(state, &sidebars, &mut tiles)).await;
            let page = crate::display::spread_render::Page {
                query: &gather_query,
                result: &result,
                viewer,
                language: &language,
                stage_ids: &stage_ids,
                heading_level: 1,
                links: spread_links(&gather_query, &result, &filter_values, link_base, sort),
                term,
                argument: params.route_args.as_ref().and_then(|args| {
                    let mut values: Vec<&String> = args.values().collect();
                    values.sort();
                    values.first().map(|v| (*v).clone())
                }),
                exposed_form: filter_form.clone(),
                filtered,
                page_sizes: page_sizes.is_some(),
                region,
                default_title: true,
                instance: None,
                eager_first_image: true,
            };
            page_assets = crate::gather::boxed(|| {
                crate::display::spread_render::render(state, page, &effective)
            })
            .await;
            page_assets.html.clone()
        }
    };

    // A term page is titled by its term, a listing by its gather (B160).
    let page_title = term
        .and_then(|t| t.get("label"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or(&gather_query.label)
        .to_string();

    // Wrap in page layout with site context.
    //
    // Everything the helper reads goes in before it is called. `requested_path`
    // because a gather alias is reached at a path that still carries its
    // language prefix and `base_path` has had it stripped; `active_language`
    // because `inject_site_context` localizes the menus for whatever language
    // the context carries at the moment it runs.
    //
    // A language set after the call still reaches `<html lang>`, so the page
    // announced itself as Italian over menus built for the default language.
    let mut context = tera::Context::new();
    if let Some(requested_path) = requested_path {
        context.insert("requested_path", requested_path);
    }
    if let Some(term) = term {
        context.insert("term", term);
    }
    // For a gather tile set to take the page's route arguments.
    if let Some(route_args) = &params.route_args {
        context.insert("route_args", route_args);
    }
    if let Some(ref lang) = query_context.language {
        context.insert("active_language", lang);
        context.insert(
            "text_direction",
            crate::middleware::language::text_direction_for_language(lang),
        );
    }
    // The page's body goes in with the context, so a section menu tile can
    // list its headings; it is read, and given ids, only if one does.
    let viewer = super::helpers::get_user_context(session, state).await;
    let sections = crate::content::headings::PageSections::new(content_html);
    crate::gather::boxed(|| {
        super::helpers::inject_site_context_with_sections(
            state,
            session,
            &viewer,
            &mut context,
            base_path,
            Some(&sections),
            tiles,
        )
    })
    .await;
    let (content_html, headings) = sections.into_parts();
    super::helpers::merge_page_assets(
        state.theme(),
        &mut context,
        &page_assets.stylesheets,
        &page_assets.scripts,
        state.runtime().map_tiles.as_ref(),
    );
    if !params.feeds.is_empty() {
        let mut feeds = params.feeds.clone();
        feeds.extend(state.feeds().links.iter().cloned());
        context.insert("feeds", &feeds);
    }

    // The breadcrumb trail, walked from the address the page was asked at
    // (its language prefix stripped, percent-decoded as aliases are stored);
    // none on the front page.
    let own_path = match requested_path {
        Some(requested) => super::helpers::page_path(state, requested),
        None => base_path.to_string(),
    };
    let anonymous = crate::tap::UserContext::anonymous();
    let breadcrumbs = super::helpers::breadcrumb_trail(
        state,
        query_context.viewer.as_ref().unwrap_or(&anonymous),
        &own_path,
        &page_title,
        &stage_ids,
        query_context
            .language
            .as_deref()
            .unwrap_or(&state.default_language()),
    )
    .await;
    if !breadcrumbs.is_empty() {
        context.insert("breadcrumbs", &breadcrumbs);
    }

    let page_html = state
        .theme()
        .render_page(base_path, &page_title, &content_html, &mut context)
        .map_err(|e| {
            tracing::error!(error = %e, "failed to render a gather page");
            GatherPageError::Failed("This page could not be displayed.".to_string())
        })?;
    let page_html = match headings {
        Some(headings) => crate::content::headings::settle(page_html, &headings),
        None => page_html,
    };

    Ok(Html(page_html))
}

/// The visitor's `?sort=` and `?order=`, when the gather exposes that sort
/// and allows that direction (`docs/design/display.md`, "Exposed sorts").
/// Anything else is no choice: the gather's own sort.
pub fn chosen_sort(
    query: &GatherQuery,
    params: &HashMap<String, String>,
) -> Option<crate::display::spread_render::ChosenSort> {
    use crate::gather::types::SortDirection;
    let field = params.get("sort")?;
    let exposed = query
        .display
        .layout
        .exposed_sorts
        .iter()
        .find(|s| s.field == *field)?;
    let direction = match params.get("order").map(String::as_str) {
        Some("desc") => SortDirection::Desc,
        Some("asc") | None => SortDirection::Asc,
        Some(_) => return None,
    };
    exposed
        .allows(&direction)
        .then(|| crate::display::spread_render::ChosenSort {
            field: exposed.field.clone(),
            direction,
        })
}

/// The page sizes `query` offers its visitors, `None` when it offers none.
async fn page_size_offer(state: &AppState, query: &GatherQuery) -> Option<page_size::Offer> {
    if !page_size::offered(query) {
        return None;
    }
    let gather = state.gather();
    let own = match query.display.items_per_page {
        Some(own) => own,
        None => gather.site_items_per_page().await,
    };
    page_size::Offer::of(
        &query.display,
        own.min(gather.max_page_size()),
        gather.site_show_all_cap().await,
    )
}

/// Whether a visitor's own choice of an exposed filter is among `values`: a
/// value the page's address gave as a route argument (`route_args`) is what
/// the page is about, not a filter.
fn is_filtered(
    query: &GatherQuery,
    values: &HashMap<String, String>,
    route_args: Option<&HashMap<String, String>>,
) -> bool {
    query.definition.filters.iter().any(|filter| {
        filter.exposed
            && values
                .get(&filter.field)
                .and_then(|value| filter_value(value))
                .is_some_and(|value| applies(filter, &value))
            && !route_args.is_some_and(|args| args.contains_key(&filter.field))
    })
}

/// Whether the engine filters by `value` for the exposed `filter`, and does
/// not leave the filter out as one nobody answered.
fn applies(filter: &crate::gather::QueryFilter, value: &FilterValue) -> bool {
    if filter.operator == crate::gather::FilterOperator::HasTagOrDescendants {
        return value.as_uuid().is_some();
    }
    !value.is_unset()
}

/// What [`content_region`] draws the sidebars' tiles from.
struct SidebarPage<'a> {
    session: &'a Session,
    viewer: &'a UserContext,
    /// The page's path, and its address as asked for.
    path: &'a str,
    requested_path: &'a str,
    language: &'a str,
    route_args: Option<&'a HashMap<String, String>>,
}

/// The place this request's page draws a gather in: the theme's content
/// column, less the sidebars that hold a tile on it. Whether one does is
/// known by drawing its tiles, which go into `tiles` for the page, so each is
/// still drawn, and its gather run, once. The front page has a layout of its
/// own in most themes, and counts as the whole viewport.
async fn content_region(
    state: &AppState,
    page: &SidebarPage<'_>,
    tiles: &mut Option<crate::services::tile::PageTiles>,
) -> crate::display::cell_width::ContentRegion {
    if super::front::is_front_page_request() {
        return crate::display::cell_width::ContentRegion::viewport();
    }
    let layout = state.theme().current_page_layout();
    let sidebar = state.theme().current_settings().sidebar;
    let regions = layout.sidebar_regions(sidebar);
    if regions.is_empty() {
        return layout.main_column(sidebar, &|_| false);
    }
    // Tiles that cannot be read are the page's to report when it draws them.
    let theme = state.theme().current_theme_name();
    let Ok(active) = state.tiles().of_page(state, &theme, page.language).await else {
        return layout.main_column(sidebar, &|_| false);
    };
    let roles = crate::services::tile::viewer_roles(page.viewer);
    let page_root = crate::content::page_builder::page_root_defaults(state.theme().components());
    let menus = Default::default();
    let standard_menus = Default::default();
    let loaded = tiles.insert(crate::services::tile::PageTiles {
        active,
        ..Default::default()
    });
    let render = crate::services::tile::TileRenderContext {
        state,
        session: page.session,
        viewer: page.viewer,
        language: page.language,
        roles: &roles,
        menus_by_name: &menus,
        standard_menus: &standard_menus,
        page_root: &page_root,
        current_path: page.requested_path,
        translations: None,
        current_item: None,
        headings: None,
        sections: None,
        route_args: page.route_args,
        visitor_chat: false,
        assets: &loaded.assets,
    };
    let (drawn, filled) =
        crate::services::tile::draw_first(&loaded.active, &regions, page.path, &render).await;
    loaded.drawn = drawn;
    layout.main_column(sidebar, &|region| filled.contains(region))
}

/// `params` without what chooses a sort (`sort`, `order`) or a page size
/// (`per_page`) when the gather exposes that choice: they are not filters.
fn without_choices(
    query: &GatherQuery,
    params: &HashMap<String, String>,
) -> HashMap<String, String> {
    let layout = &query.display.layout;
    let sorts = !layout.exposed_sorts.is_empty();
    let sizes = page_size::offered(query);
    params
        .iter()
        .filter(|(k, _)| match k.as_str() {
            "sort" | "order" => !sorts,
            page_size::PARAM => !sizes,
            _ => true,
        })
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect()
}

/// Run `query` for a page: its definition with the visitor's chosen sort in
/// place of its own, `per_page` (a tile's or reference's limit) in place of
/// its page size, and its `offset`: the rows another spread on the page
/// already shows are skipped, counted after item access as the page's are.
#[allow(clippy::too_many_arguments)] // A gather run's parts, as the service takes them.
pub async fn run_gather(
    state: &AppState,
    query: &GatherQuery,
    page: u32,
    exposed_filters: HashMap<String, FilterValue>,
    stage_ids: &[Uuid],
    context: &QueryContext,
    sort: Option<&crate::display::spread_render::ChosenSort>,
    per_page: Option<u32>,
) -> anyhow::Result<crate::gather::GatherResult> {
    let mut definition = std::borrow::Cow::Borrowed(&query.definition);
    if let Some(sort) = sort {
        // The visitor's sort first, then the gather's own as tie-breakers,
        // so rows equal on the chosen field keep one order across pages.
        let own = std::mem::take(&mut definition.to_mut().sorts);
        let sorts = &mut definition.to_mut().sorts;
        sorts.push(crate::gather::QuerySort {
            as_listed: false,
            table_alias: None,
            field: sort.field.clone(),
            direction: sort.direction.clone(),
            nulls: None,
        });
        sorts.extend(own.into_iter().filter(|s| s.field != sort.field));
    }
    let mut display = std::borrow::Cow::Borrowed(&query.display);
    if let Some(per_page) = per_page {
        display.to_mut().items_per_page = Some(per_page);
    }
    crate::gather::boxed(|| {
        state.gather().execute_definition_after(
            &definition,
            &display,
            page,
            query.display.layout.offset,
            exposed_filters,
            stage_ids,
            context,
        )
    })
    .await
}

/// Where a gather's own page is: its canonical URL, else its first route
/// that takes no arguments, else `/gather/{query_id}`.
pub fn gather_page_path(query: &GatherQuery) -> String {
    query
        .display
        .canonical_url
        .clone()
        .or_else(|| {
            query
                .display
                .routes
                .iter()
                .find(|route| route.params.is_empty())
                .map(|route| route.path.clone())
        })
        .unwrap_or_else(|| format!("/gather/{}", query.query_id))
}

/// Where a spread's links point: its pager, its gather's own page, and
/// where its sort links lead, the page's filters kept.
pub fn spread_links(
    query: &GatherQuery,
    result: &crate::gather::GatherResult,
    filter_values: &HashMap<String, String>,
    link_base: &str,
    sort: Option<crate::display::spread_render::ChosenSort>,
) -> crate::display::spread_render::Links {
    let prefix = build_page_url_prefix(link_base, filter_values);
    let pager = if shows_pager(result) {
        pager_context(&prefix, result, query.display.pager.zero_based)
    } else {
        serde_json::Value::Null
    };
    let unsorted: HashMap<String, String> = filter_values
        .iter()
        .filter(|(k, _)| !matches!(k.as_str(), "sort" | "order"))
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    crate::display::spread_render::Links {
        pager,
        more_url: Some(gather_page_path(query)),
        sort_prefix: build_page_url_prefix(link_base, &unsorted),
        sort,
    }
}

/// A `list` gather of items with its own template, as before spreads: its
/// rows through the lens the theme's `post_list` asks for, given to the
/// template as `post_list`. `None` for any other gather.
async fn legacy_post_list(
    state: &AppState,
    query: &GatherQuery,
    result: &crate::gather::GatherResult,
    viewer: Option<&UserContext>,
    language: &str,
    stage_ids: &[Uuid],
) -> Option<crate::display::post_list::Drawn> {
    let viewer = viewer?;
    if query.definition.base_table != "item"
        || query.display.format != crate::gather::types::DisplayFormat::List
        || result.items.is_empty()
    {
        return None;
    }
    let item_type = query.definition.item_type.as_deref();
    let rows: Vec<crate::display::listing::Row> = result
        .items
        .iter()
        .map(|row| crate::display::listing::Row::from_gather(row, item_type))
        .collect::<Option<_>>()?;
    Some(
        crate::display::post_list::render(state, viewer, rows, language, stage_ids, &[], None)
            .await,
    )
}

/// The columns a tabular gather template renders, as `{field, label}` pairs.
///
/// `gather/query--table.html` iterates `columns`, and nothing put it in the
/// context, so every query in `table` format failed to render and fell back to
/// an untitled dump of whatever keys the rows happened to carry.
///
/// A query that names its fields gets those, in the order it declared them,
/// under their labels. A query that names none is a `SELECT base.*`, which is
/// what every core administrative listing is, and its columns can only come
/// from the rows themselves: the first row's keys, which is also what the
/// non-template fallback has always shown.
fn gather_columns(query: &GatherQuery, rows: &[serde_json::Value]) -> Vec<serde_json::Value> {
    if !query.definition.fields.is_empty() {
        return query
            .definition
            .fields
            .iter()
            .map(|f| {
                serde_json::json!({
                    "field": f.result_key(),
                    "label": f.display_label(),
                })
            })
            .collect();
    }

    rows.first()
        .and_then(serde_json::Value::as_object)
        .map(|obj| {
            obj.keys()
                .map(|key| serde_json::json!({ "field": key, "label": key }))
                .collect()
        })
        .unwrap_or_default()
}

// The rendered parts of the page, each its own argument, as the page
// template takes them.
#[allow(clippy::too_many_arguments)]
fn render_gather_with_theme(
    state: &AppState,
    template: &str,
    query: &GatherQuery,
    result: &crate::gather::GatherResult,
    filter_values: &HashMap<String, String>,
    base_path: &str,
    preload: &WidgetPreloadData,
    filter_form: &str,
    term: Option<&serde_json::Value>,
    post_list: Option<&str>,
    language: &str,
    filtered: bool,
    page_sizes: bool,
) -> Option<String> {
    // Build context
    let mut context = tera::Context::new();
    // As the page and item templates have it, for a theme that prints words
    // of its own.
    context.insert("active_language", language);
    context.insert("query", query);
    context.insert("rows", &result.items);
    // The rows drawn through their lens, when they are items
    // (`execute_and_render`).
    if let Some(post_list) = post_list {
        context.insert("post_list", post_list);
    }
    if let Some(term) = term {
        context.insert("term", term);
    }
    // What an empty listing says: the gather's text for the case, if any,
    // and whether a visitor's filter emptied it.
    context.insert("filtered", &filtered);
    context.insert(
        "empty_html",
        &crate::display::spread_render::empty_html(query, filtered, language),
    );
    context.insert("columns", &gather_columns(query, &result.items));
    context.insert("total", &result.total);
    context.insert("page", &result.page);
    context.insert("per_page", &result.per_page);
    context.insert("total_pages", &result.total_pages);
    context.insert("has_next", &result.has_next);
    context.insert("has_prev", &result.has_prev);
    context.insert("base_path", base_path);

    // The exposed filter form, built through the form pipeline (empty when
    // the query exposes none); the filters' metadata and values stay in the
    // context for a theme's own template.
    context.insert("exposed_filter_form", filter_form);
    let exposed_filters = collect_exposed_filters(query, preload);
    context.insert("exposed_filters", &exposed_filters);
    context.insert("filter_values", filter_values);

    // Pager info
    if (query.display.pager.enabled || page_sizes) && shows_pager(result) {
        context.insert(
            "pager",
            &pager_context(
                &build_page_url_prefix(base_path, filter_values),
                result,
                query.display.pager.zero_based,
            ),
        );
    }

    state
        .theme()
        .tera()
        .render(template, &context)
        .inspect_err(
            |e| tracing::warn!(template = %template, error = ?e, "gather template render failed"),
        )
        .ok()
}

// -------------------------------------------------------------------------
// Widget preloading
// -------------------------------------------------------------------------

/// Pre-fetched data needed by exposed-filter widgets during rendering.
#[derive(Default)]
struct WidgetPreloadData {
    /// Tags (with depth) for `CategorySelect` widgets, keyed by the filter's
    /// field and the category ([`option_key`]): two filters on one vocabulary
    /// each list the terms their own field holds.
    category_options: HashMap<(String, String), Vec<TagWithDepth>>,
    /// Distinct values for `DynamicOptions` widgets, keyed by the filter's
    /// field and the source field path ([`option_key`]).
    dynamic_options: HashMap<(String, String), Arc<OptionValues>>,
    /// A `List` field's allowed values (key, label), keyed by the filter's
    /// field path (`fields.<name>`), for a `Text` (the default) widget on a
    /// `List` field of the query's `item_type`: no new `ExposedWidget`
    /// variant, the field's own type decides the control.
    list_options: HashMap<String, Vec<(String, String)>>,
}

/// The key of one filter's options in [`WidgetPreloadData`]: the filter's own
/// field, whose value does not narrow them, and `source`, the category or the
/// field they are read from.
fn option_key(filter_field: &str, source: &str) -> (String, String) {
    (filter_field.to_string(), source.to_string())
}

/// Pre-fetch all widget data required by the exposed filters of `query`.
///
/// Uses `active_filters` to apply faceted scoping: each widget's option list
/// is restricted to values that produce at least one result when combined with
/// the other currently-active filter selections.
///
/// Dynamic options and category terms come only from items `viewer` may open on
/// `stage_ids` ([`crate::gather::FacetAccess`], built once here for every
/// filter), and never from a field they may not see: such a field offers
/// nothing, and its value in the request does not narrow the other lists, as
/// it does not narrow the results. In a gather of every type, the items of a
/// type on which such a field is hidden are left out. When the rule or a list cannot be read the
/// filter offers nothing. A gather over something other than items lists its
/// vocabulary whole: no item holds its values.
///
/// Called once per request before any rendering so that both the theme
/// template path and the fallback HTML path share the same data.
async fn preload_widget_data(
    state: &AppState,
    viewer: &UserContext,
    query: &GatherQuery,
    active_filters: &HashMap<String, FilterValue>,
    stage_ids: &[Uuid],
) -> WidgetPreloadData {
    let item_type = query.definition.item_type.as_deref().unwrap_or("");
    let all_exposed = &query.definition.filters;
    let mut category_options: HashMap<(String, String), Vec<TagWithDepth>> = HashMap::new();
    let mut dynamic_options: HashMap<(String, String), Arc<OptionValues>> = HashMap::new();
    // Each vocabulary's terms, read once: none from one the viewer may not read.
    let mut vocabularies: HashMap<String, Vec<TagWithDepth>> = HashMap::new();
    let mut list_options: HashMap<String, Vec<(String, String)>> = HashMap::new();
    // The type's definition, read once for every exposed field filter and
    // only when there is one.
    let content_type = query
        .definition
        .filters
        .iter()
        .any(|f| f.exposed && f.field.starts_with("fields."))
        .then(|| state.content_types().get(item_type))
        .flatten();

    let over_items =
        query.definition.base_table == "item" && query.definition.record_type.is_none();
    let draws_on_items = over_items
        && query.definition.filters.iter().any(|f| {
            f.exposed
                && matches!(
                    f.widget,
                    ExposedWidget::CategorySelect { .. } | ExposedWidget::DynamicOptions { .. }
                )
        });
    let access = if draws_on_items {
        state
            .gather()
            .facet_access(&query.definition, viewer, stage_ids)
            .await
            .inspect_err(|e| {
                tracing::warn!(
                    query_id = %query.query_id,
                    error = %e,
                    "the items a filter's options may come from could not be decided; \
                     the filters offer nothing"
                );
            })
            .ok()
    } else {
        None
    };
    // The fields the viewer may not see (B531), of every one the options read
    // or are narrowed by.
    let field_name = |path: &str| {
        let path = path.strip_prefix("fields.").unwrap_or(path);
        crate::gather::governing_field(path).to_string()
    };
    // A `List` field left at the default Text widget lists its allowed values.
    let list_field = |filter: &crate::gather::QueryFilter| {
        let name = filter.field.strip_prefix("fields.")?;
        content_type
            .as_ref()?
            .fields
            .iter()
            .find(|f| f.field_name == name)
            .filter(|def| {
                filter.widget == ExposedWidget::Text
                    && matches!(def.field_type, trovato_sdk::types::FieldType::List)
            })
    };
    let mut hidden_fields: HashSet<String> = HashSet::new();
    // The same per type, for a gather of every type: a field may be hidden on
    // one type and open on another.
    let mut hidden_on: Vec<(String, HashSet<String>)> = Vec::new();
    if draws_on_items
        || all_exposed
            .iter()
            .any(|f| f.exposed && list_field(f).is_some())
    {
        let mut asked: Vec<String> = Vec::new();
        for filter in all_exposed.iter().filter(|f| f.exposed) {
            asked.push(field_name(&filter.field));
            if let ExposedWidget::DynamicOptions { source_field, .. } = &filter.widget {
                asked.push(field_name(source_field));
            }
        }
        asked.sort();
        asked.dedup();
        let hidden_of = async |item_type: &str, names: &[String]| -> HashSet<String> {
            state
                .items()
                .field_access_decisions(viewer, item_type, names, "view")
                .await
                .into_iter()
                .filter(|(_, seen)| !seen)
                .map(|(name, _)| name)
                .collect()
        };
        if item_type.is_empty() {
            // Comment types too, which are in no list of content types.
            let types = state.content_types();
            let comment_types = types.comment_types().await.map_err(|e| {
                tracing::error!(error = %e, "failed to read the comment types for a gather's options");
            });
            // Unread, they may hide any field: no list is offered then.
            let Ok(comment_types) = comment_types else {
                return Default::default();
            };
            let content = types.list().into_iter().map(|t| (t, false));
            for (t, comments) in content.chain(comment_types.into_iter().map(|t| (t, true))) {
                // A comment may hold a value of a field its type has no more.
                let names: Vec<String> = asked
                    .iter()
                    .filter(|name| comments || t.fields.iter().any(|f| &f.field_name == *name))
                    .cloned()
                    .collect();
                if names.is_empty() {
                    continue;
                }
                let hidden = hidden_of(&t.machine_name, &names).await;
                if !hidden.is_empty() {
                    hidden_on.push((t.machine_name, hidden));
                }
            }
            // In the order of the names, so one rule has one cache key.
            hidden_on.sort_by(|a, b| a.0.cmp(&b.0));
        } else {
            hidden_fields = hidden_of(item_type, &asked).await;
        }
    }
    let is_hidden = |path: &str| hidden_fields.contains(&field_name(path));
    let active: HashMap<String, FilterValue> = active_filters
        .iter()
        .filter(|(field, _)| !is_hidden(field))
        .map(|(field, value)| (field.clone(), value.clone()))
        .collect();

    for filter in query.definition.filters.iter().filter(|f| f.exposed) {
        match &filter.widget {
            ExposedWidget::Text => {
                if let Some(def) = list_field(filter).filter(|_| !is_hidden(&filter.field)) {
                    list_options.insert(
                        filter.field.clone(),
                        crate::content::field_value::list_options(&def.settings),
                    );
                }
            }
            ExposedWidget::CategorySelect { category } => {
                let key = option_key(&filter.field, category);
                // None from a field the viewer may not see (B531).
                if category_options.contains_key(&key) || is_hidden(&filter.field) {
                    continue;
                }
                if !vocabularies.contains_key(category) {
                    let tags = vocabulary_terms(state, viewer, category).await;
                    vocabularies.insert(category.clone(), tags);
                }
                let all_tags = vocabularies.get(category).map_or(&[][..], Vec::as_slice);
                if all_tags.is_empty() {
                    continue;
                }
                // In a gather of every type, not from a type on which this
                // field, or one that narrows the list, is hidden.
                let left_out: Vec<&str> = hidden_on
                    .iter()
                    .filter(|(_, hidden)| {
                        hidden.contains(&field_name(&filter.field))
                            || active.keys().any(|f| hidden.contains(&field_name(f)))
                    })
                    .map(|(t, _)| t.as_str())
                    .collect();
                let access = access.as_ref().map(|a| a.without_types(&left_out));
                let reachable = match (over_items, access.as_ref()) {
                    (false, _) => None,
                    (true, None) => Some(HashSet::new()),
                    (true, Some(access)) => Some(
                        state
                            .gather()
                            .fetch_faceted_reachable_tag_ids(
                                &filter.field,
                                item_type,
                                all_exposed,
                                &filter.field,
                                &active,
                                access,
                            )
                            .await
                            .unwrap_or_else(|e| {
                                tracing::warn!(
                                    field = %filter.field,
                                    error = %e,
                                    "failed to fetch reachable tag IDs for faceted widget"
                                );
                                HashSet::new()
                            }),
                    ),
                };
                category_options.insert(key, filter_visible_tags(all_tags, reachable));
            }
            ExposedWidget::DynamicOptions { source_field, .. } => {
                let key = option_key(&filter.field, source_field);
                // None of a field the viewer may not see (B531).
                let Some(access) = access
                    .as_ref()
                    .filter(|_| !dynamic_options.contains_key(&key) && !is_hidden(source_field))
                else {
                    continue;
                };
                let values = state
                    .gather()
                    .fetch_faceted_distinct_values(
                        source_field,
                        item_type,
                        all_exposed,
                        &filter.field,
                        &active,
                        access,
                    )
                    .await
                    .unwrap_or_else(|e| {
                        tracing::warn!(
                            source_field,
                            error = %e,
                            "failed to preload dynamic options for widget"
                        );
                        Arc::default()
                    });
                dynamic_options.insert(key, values);
            }
            ExposedWidget::Boolean => {}
        }
    }

    WidgetPreloadData {
        category_options,
        dynamic_options,
        list_options,
    }
}

/// The terms of `category` in tree order, for a filter's options: none when the
/// viewer may not read the vocabulary (B189; a site-wide one always reads), or
/// when it cannot be read.
async fn vocabulary_terms(
    state: &AppState,
    viewer: &UserContext,
    category: &str,
) -> Vec<TagWithDepth> {
    match state.categories().get_category(category).await {
        Ok(Some(vocabulary)) => {
            if !crate::content::owned_vocabulary::may_view(state, viewer, &vocabulary).await {
                return Vec::new();
            }
        }
        // Missing: the lookup below finds nothing and says so.
        Ok(None) => {}
        Err(_) => return Vec::new(),
    }
    let tags = state
        .categories()
        .list_tags_with_depth(category)
        .await
        .unwrap_or_else(|e| {
            tracing::warn!(
                category,
                error = %e,
                "failed to preload category options for widget"
            );
            Vec::new()
        });
    if tags.is_empty() {
        tracing::warn!(
            category,
            "category_select widget: category not found or has no tags"
        );
    }
    tags
}

/// Filter a flat DFS-ordered category tag list to tags reachable given the current scope.
///
/// When `reachable` is `None` (the gather is not over items), all tags are returned unchanged.
/// When `reachable` is `Some(set)`, returns tags that are either directly in
/// `reachable` or are an ancestor of a reachable tag (to preserve tree structure).
fn filter_visible_tags(
    all_tags: &[TagWithDepth],
    reachable: Option<HashSet<Uuid>>,
) -> Vec<TagWithDepth> {
    let Some(reachable) = reachable else {
        return all_tags.to_vec();
    };

    if reachable.is_empty() {
        return Vec::new();
    }

    let n = all_tags.len();
    let mut visible = vec![false; n];

    // Forward pass: mark directly reachable tags.
    for (i, twd) in all_tags.iter().enumerate() {
        if reachable.contains(&twd.tag.id) {
            visible[i] = true;
        }
    }

    // Backward pass: for each visible tag with depth > 0, mark its direct parent
    // (the last preceding tag whose depth is exactly one less).
    for i in (0..n).rev() {
        if visible[i] && all_tags[i].depth > 0 {
            let parent_depth = all_tags[i].depth - 1;
            for j in (0..i).rev() {
                if all_tags[j].depth == parent_depth {
                    visible[j] = true;
                    break;
                }
            }
        }
    }

    all_tags
        .iter()
        .zip(visible.iter())
        .filter(|(_, v)| **v)
        .map(|(t, _)| t.clone())
        .collect()
}

// -------------------------------------------------------------------------
// Helpers
// -------------------------------------------------------------------------

/// The exposed filter values a request's parameters give, as a gather run
/// reads them (`page` and `stage` are not filters).
pub fn exposed_filter_values(params: &HashMap<String, String>) -> HashMap<String, FilterValue> {
    parse_filter_params(params)
}

fn parse_filter_params(params: &HashMap<String, String>) -> HashMap<String, FilterValue> {
    params
        .iter()
        .filter(|(k, _)| !["page", "stage"].contains(&k.as_str()))
        .filter_map(|(k, v)| Some((k.clone(), filter_value(v)?)))
        .collect()
}

/// The filter value a parameter's text is: read as JSON, else the text
/// itself. `None` for one that names no value: blank, `null`, an object or an
/// empty list.
fn filter_value(text: &str) -> Option<FilterValue> {
    if text.is_empty() {
        return None;
    }
    match serde_json::from_str::<serde_json::Value>(text) {
        Ok(json) => json_to_filter_value(json),
        Err(_) => Some(FilterValue::String(text.to_string())),
    }
}

/// Build the URL prefix used for pager links, preserving active filter params.
///
/// Returns `/gather/{query_id}?{encoded_filters}&` when filters are present,
/// or `/gather/{query_id}?` when no filters are active. Callers append `page=N`.
fn build_page_url_prefix(base_path: &str, filter_values: &HashMap<String, String>) -> String {
    let active: Vec<String> = filter_values
        .iter()
        .filter(|(k, v)| !["page", "stage"].contains(&k.as_str()) && !v.is_empty())
        .map(|(k, v)| format!("{}={}", urlencoding::encode(k), urlencoding::encode(v)))
        .collect::<Vec<_>>();
    // Sorted, so the same listing always links to the same address.
    let mut active = active;
    active.sort();

    let joined = active.join("&");
    if active.is_empty() {
        format!("{base_path}?")
    } else {
        format!("{base_path}?{joined}&")
    }
}

fn json_to_filter_value(value: serde_json::Value) -> Option<FilterValue> {
    match value {
        serde_json::Value::String(s) => {
            // Try to parse as UUID
            if let Ok(uuid) = uuid::Uuid::parse_str(&s) {
                Some(FilterValue::Uuid(uuid))
            } else {
                Some(FilterValue::String(s))
            }
        }
        serde_json::Value::Number(n) => {
            if let Some(i) = n.as_i64() {
                Some(FilterValue::Integer(i))
            } else {
                n.as_f64().map(FilterValue::Float)
            }
        }
        serde_json::Value::Bool(b) => Some(FilterValue::Boolean(b)),
        serde_json::Value::Array(arr) => {
            let values: Vec<FilterValue> =
                arr.into_iter().filter_map(json_to_filter_value).collect();
            if values.is_empty() {
                None
            } else {
                Some(FilterValue::List(values))
            }
        }
        _ => None,
    }
}

/// Collect exposed filter metadata from a query definition, including widget
/// type information and pre-fetched option lists for select/autocomplete widgets.
fn collect_exposed_filters(
    query: &GatherQuery,
    preload: &WidgetPreloadData,
) -> Vec<serde_json::Value> {
    query
        .definition
        .filters
        .iter()
        .filter(|f| f.exposed)
        .map(|f| {
            let label = f.exposed_label.as_deref().unwrap_or(&f.field);
            match &f.widget {
                ExposedWidget::Boolean => serde_json::json!({
                    "field": f.field,
                    "label": label,
                    "widget_type": "boolean",
                }),
                ExposedWidget::CategorySelect { category } => {
                    let options: Vec<serde_json::Value> = preload
                        .category_options
                        .get(&option_key(&f.field, category))
                        .map(|tags| {
                            tags.iter()
                                .map(|twd| {
                                    serde_json::json!({
                                        "value": twd.tag.id,
                                        "label": twd.tag.label,
                                        "depth": twd.depth,
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    serde_json::json!({
                        "field": f.field,
                        "label": label,
                        "widget_type": "category_select",
                        "options": options,
                    })
                }
                ExposedWidget::DynamicOptions {
                    source_field,
                    autocomplete_threshold,
                } => {
                    let options = preload
                        .dynamic_options
                        .get(&option_key(&f.field, source_field))
                        .cloned()
                        .unwrap_or_default();
                    let is_autocomplete = options.values.len() > *autocomplete_threshold;
                    serde_json::json!({
                        "field": f.field,
                        "label": label,
                        "widget_type": "dynamic_options",
                        "options": options.values,
                        "is_autocomplete": is_autocomplete,
                        "more_options": options.more,
                    })
                }
                ExposedWidget::Text => match preload.list_options.get(&f.field) {
                    Some(options) => serde_json::json!({
                        "field": f.field,
                        "label": label,
                        "widget_type": "list_select",
                        "options": options
                            .iter()
                            .map(|(key, label)| serde_json::json!({ "value": key, "label": label }))
                            .collect::<Vec<_>>(),
                    }),
                    None => serde_json::json!({
                        "field": f.field,
                        "label": label,
                        "widget_type": "text",
                    }),
                },
            }
        })
        .collect()
}

/// The id of a gather page's exposed filter form.
pub const EXPOSED_FILTER_FORM_ID: &str = "gather_exposed_filters";

/// The name of the exposed filter form's Apply button, which a browser sends
/// with the filters; it is no filter, so pager links leave it out.
const EXPOSED_FILTER_SUBMIT: &str = "op";

/// What a filter says when its field holds more values than it lists
/// ([`crate::gather::GatherService::DISTINCT_VALUES_LIMIT`]).
const MORE_OPTIONS_NOTICE: &str = "Only the first 200 values are listed.";

/// The exposed filter form of `query` (B83c): a GET form to `base_path`
/// holding each exposed filter's widget with its value from `filter_values`,
/// or `None` when the query exposes no filter, no sort and no page size
/// (`size_choice`: the choices, and the one the page shows). [`execute_and_render`] builds
/// it through the form pipeline, for the theme template and the fallback
/// markup alike.
///
/// A boolean filter is a select of Yes and No; a category select lists the
/// category's terms indented by depth; dynamic options are a select up to
/// their threshold and, above it, a text field the browser completes from a
/// datalist of the values, and says so when more values exist than are listed;
/// a text filter on a `List` field is a select of its
/// allowed values (labels shown, keys submitted, B302); any other text filter
/// is a text field. Each field is named for its filter, so the query string
/// the form sends is the one the gather reads.
fn exposed_filter_form(
    query: &GatherQuery,
    filter_values: &HashMap<String, String>,
    base_path: &str,
    preload: &WidgetPreloadData,
    size_choice: Option<(Vec<(String, String)>, String)>,
) -> Option<crate::form::Form> {
    use crate::form::{Form, FormElement};

    let exposed: Vec<_> = query
        .definition
        .filters
        .iter()
        .filter(|f| f.exposed)
        .collect();
    let sorts = &query.display.layout.exposed_sorts;
    if exposed.is_empty() && sorts.is_empty() && size_choice.is_none() {
        return None;
    }

    let mut form = Form::new(EXPOSED_FILTER_FORM_ID)
        .method("get")
        .action(base_path)
        .attribute("class", "gather-exposed-filters");
    for (weight, filter) in (0..).zip(&exposed) {
        let label = filter.exposed_label.as_deref().unwrap_or(&filter.field);
        let current = filter_values
            .get(&filter.field)
            .cloned()
            .unwrap_or_default();
        let element = match &filter.widget {
            ExposedWidget::Boolean => FormElement::select(vec![
                ("true".to_string(), "Yes".to_string()),
                ("false".to_string(), "No".to_string()),
            ])
            .placeholder("Any"),
            ExposedWidget::CategorySelect { category } => {
                let tags = preload
                    .category_options
                    .get(&option_key(&filter.field, category))
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                FormElement::select(
                    tags.iter()
                        .map(|twd| {
                            let depth = usize::try_from(twd.depth).unwrap_or(0);
                            let indent = "\u{00a0}\u{00a0}".repeat(depth);
                            (twd.tag.id.to_string(), format!("{indent}{}", twd.tag.label))
                        })
                        .collect(),
                )
                .placeholder("Any")
            }
            ExposedWidget::DynamicOptions {
                source_field,
                autocomplete_threshold,
            } => {
                let options = preload
                    .dynamic_options
                    .get(&option_key(&filter.field, source_field))
                    .cloned()
                    .unwrap_or_default();
                let values = &options.values;
                let element = if values.len() > *autocomplete_threshold {
                    let list = format!("{}-options", filter.field);
                    let options: String = values
                        .iter()
                        .map(|v| format!("<option value=\"{}\"></option>", escape_html(v)))
                        .collect();
                    FormElement::textfield()
                        .attribute("list", list.clone())
                        .suffix(format!(
                            "<datalist id=\"{}\">{options}</datalist>",
                            escape_html(&list)
                        ))
                } else {
                    FormElement::select(values.iter().map(|v| (v.clone(), v.clone())).collect())
                        .placeholder("Any")
                };
                if options.more {
                    element.description(MORE_OPTIONS_NOTICE)
                } else {
                    element
                }
            }
            // A List field left at the default Text widget: a select of its
            // allowed values (labels shown, keys submitted) rather than a
            // free text box, the same accommodation `CategorySelect` and
            // `DynamicOptions` get above (B302).
            ExposedWidget::Text => match preload.list_options.get(&filter.field) {
                Some(options) => FormElement::select(
                    options
                        .iter()
                        .map(|(key, label)| (key.clone(), label.clone()))
                        .collect(),
                )
                .placeholder("Any"),
                None => FormElement::textfield(),
            },
        };
        form = form.element(
            filter.field.clone(),
            element.title(label).default_value(current).weight(weight),
        );
    }
    // The exposed sorts, after the filters: "Sort by" and its direction,
    // the same `sort` and `order` a table's sortable headings link with.
    if !sorts.is_empty() {
        let value = |key: &str| filter_values.get(key).cloned().unwrap_or_default();
        form = form
            .element(
                "sort",
                FormElement::select(
                    sorts
                        .iter()
                        .map(|s| (s.field.clone(), s.label.clone()))
                        .collect(),
                )
                .placeholder("Default")
                .title("Sort by")
                .default_value(value("sort"))
                .weight(i32::MAX - 3),
            )
            .element(
                "order",
                FormElement::select(vec![
                    ("asc".to_string(), "Ascending".to_string()),
                    ("desc".to_string(), "Descending".to_string()),
                ])
                .title("Order")
                .default_value(value("order"))
                .weight(i32::MAX - 2),
            );
    }
    // Last before the buttons: how many results a page shows.
    if let Some((options, chosen)) = size_choice {
        form = form.element(
            page_size::PARAM,
            FormElement::select(options)
                .title("Results per page")
                .placeholder("")
                .default_value(chosen)
                .weight(i32::MAX - 1),
        );
    }
    let clear = format!(
        "<a href=\"{}\" class=\"btn btn--secondary\">Clear</a>",
        escape_html(base_path)
    );
    Some(form.element(
        EXPOSED_FILTER_SUBMIT,
        FormElement::submit("Apply").suffix(clear).weight(i32::MAX),
    ))
}

/// Render gather content as an HTML fragment (no page wrapper), with the
/// exposed filter form `filter_form` already rendered (empty for none).
fn render_gather_content_html(
    query: &GatherQuery,
    result: &crate::gather::GatherResult,
    filter_values: &HashMap<String, String>,
    base_path: &str,
    filter_form: &str,
    term: Option<&serde_json::Value>,
    language: &str,
    filtered: bool,
) -> String {
    let mut html = String::new();

    // Title: the term a term page is about, else the gather's label.
    let title = term
        .and_then(|t| t.get("label"))
        .and_then(serde_json::Value::as_str)
        .unwrap_or(&query.label);
    html.push_str(&format!("<h1>{}</h1>\n", escape_html(title)));

    if let Some(ref desc) = query.description {
        html.push_str(&format!("<p>{}</p>\n", escape_html(desc)));
    }

    html.push_str(filter_form);

    // Results
    if result.items.is_empty() {
        let empty = crate::display::spread_render::empty_html(query, filtered, language)
            .unwrap_or_else(|| {
                escape_html(&crate::i18n::text(
                    if filtered {
                        "Nothing matches your filters."
                    } else {
                        "No results found."
                    },
                    &[],
                ))
            });
        html.push_str(&format!("<div class=\"empty\">{empty}</div>\n"));
    } else {
        html.push_str("<table class=\"table\">\n<thead>\n<tr>\n");

        if let Some(first) = result.items.first()
            && let Some(obj) = first.as_object()
        {
            for key in obj.keys() {
                html.push_str(&format!("<th>{}</th>\n", escape_html(key)));
            }
            html.push_str("</tr>\n</thead>\n<tbody>\n");

            for item in &result.items {
                html.push_str("<tr>\n");
                if let Some(obj) = item.as_object() {
                    for key in obj.keys() {
                        let value = obj
                            .get(key)
                            .map(|v| match v {
                                serde_json::Value::String(s) => s.clone(),
                                serde_json::Value::Null => "".to_string(),
                                other => other.to_string(),
                            })
                            .unwrap_or_default();
                        html.push_str(&format!("<td>{}</td>\n", escape_html(&value)));
                    }
                }
                html.push_str("</tr>\n");
            }
        }

        html.push_str("</tbody>\n</table>\n");
    }

    // Pager
    if query.display.pager.enabled && result.total_pages > 1 {
        html.push_str("<div class=\"pager\">\n");

        if query.display.pager.show_count {
            if result.total_is_lower_bound {
                html.push_str(&format!(
                    "<span>Showing page {} of at least {} (at least {} total)</span>\n",
                    result.page, result.total_pages, result.total
                ));
            } else {
                html.push_str(&format!(
                    "<span>Showing page {} of {} ({} total)</span>\n",
                    result.page, result.total_pages, result.total
                ));
            }
        }

        let prefix = build_page_url_prefix(base_path, filter_values);
        let zero_based = query.display.pager.zero_based;
        if result.has_prev {
            html.push_str(&format!(
                "<a href=\"{}\">Previous</a>\n",
                escape_html(&result_page_href(
                    &prefix,
                    result,
                    result.page - 1,
                    zero_based
                ))
            ));
        }

        if let Some(next) = next_page_href(&prefix, result, zero_based) {
            html.push_str(&format!("<a href=\"{}\">Next</a>\n", escape_html(&next)));
        }

        html.push_str("</div>\n");
    }

    html
}

/// Build a list of page numbers (and `"..."` ellipsis sentinels) for pager templates.
///
/// Always includes page 1, the last page, and a window of 2 pages either side
/// of the current page.  Gaps are filled with the string `"..."`.
/// Returns an empty list when `total == 0`.
fn compute_page_list(current: u32, total: u32) -> Vec<serde_json::Value> {
    if total == 0 {
        return vec![];
    }

    let window = 2u32;
    let mut shown = std::collections::BTreeSet::new();
    shown.insert(1u32);
    shown.insert(total);
    // Clamp lower bound to 1 so page 0 is never inserted when current < window.
    let lo = current.saturating_sub(window).max(1);
    let hi = std::cmp::min(current + window, total);
    for p in lo..=hi {
        shown.insert(p);
    }

    let mut pages: Vec<serde_json::Value> = Vec::new();
    let mut last = 0u32;
    for &p in &shown {
        if last > 0 && p > last + 1 {
            pages.push(serde_json::json!("..."));
        }
        pages.push(serde_json::json!(p));
        last = p;
    }
    pages
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod pager_tests {
    use super::{compute_page_list, pager_context, result_page};

    /// Past the access scan cap (B399) the pager links pages by their
    /// `page_at`, lists no further than it can reach, and ends open.
    #[test]
    fn a_lower_bound_pager_links_anchors_and_ends_open() {
        let mut result = crate::gather::GatherResult::new(Vec::new(), 2000, 101, 10);
        result = result.with_access_paging(
            true,
            Some(102),
            None,
            [
                (102, "1010.1010.ab.cd".to_string()),
                (103, "1020.1020.ef.cd".to_string()),
            ]
            .into_iter()
            .collect(),
        );
        let pager = pager_context("/blog?", &result, false);
        assert_eq!(
            pager["next_url"], "/blog?page=102&page_at=1010.1010.ab.cd",
            "{pager}"
        );
        assert_eq!(pager["prev_url"], "/blog?page=100", "{pager}");
        let pages: Vec<String> = pager["pages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.to_string())
            .collect();
        assert_eq!(
            pages,
            ["1", "\"...\"", "99", "100", "101", "102", "103", "\"...\""],
            "{pager}"
        );
        assert_eq!(pager["total_is_lower_bound"], true);
    }

    /// A page asked for again, counted on from where its scan stopped.
    #[test]
    fn a_retry_link_asks_for_the_same_page() {
        let result = crate::gather::GatherResult::new(Vec::new(), 1000, 150, 10)
            .with_access_paging(
                true,
                Some(150),
                Some("1000.2000.ab.cd".to_string()),
                Default::default(),
            );
        let pager = pager_context("/blog?", &result, false);
        assert_eq!(
            pager["next_url"], "/blog?page=150&page_at=1000.2000.ab.cd",
            "{pager}"
        );
    }

    /// A zero-based first page has no query string of its own; its
    /// continuation link still carries `page_at` in one.
    #[test]
    fn a_zero_based_first_page_continues_with_a_query_string() {
        let result = crate::gather::GatherResult::new(Vec::new(), 0, 1, 10).with_access_paging(
            true,
            Some(1),
            Some("0.-.1000.cd".to_string()),
            Default::default(),
        );
        let pager = pager_context("/blog?", &result, true);
        assert_eq!(pager["next_url"], "/blog?page_at=0.-.1000.cd", "{pager}");
    }

    /// Exactly a scan's worth of rows: the count cannot know it is complete,
    /// so Next is offered, but the pager claims no page it has not counted.
    #[test]
    fn a_lower_bound_claims_no_uncounted_page() {
        let result = crate::gather::GatherResult::new(Vec::new(), 1000, 100, 10)
            .with_access_paging(true, Some(101), None, Default::default());
        assert_eq!(result.total_pages, 100);
        let pager = pager_context("/blog?", &result, false);
        assert_eq!(pager["total_pages"], 100, "{pager}");
        assert_eq!(pager["next_url"], "/blog?page=101", "{pager}");
        let last = pager["pages"]
            .as_array()
            .unwrap()
            .iter()
            .rev()
            .nth(1)
            .cloned();
        assert_eq!(last, Some(serde_json::json!(100)), "{pager}");
    }

    /// The API's page says what the pager says: a total that is a lower
    /// bound, and where to read on from, `page_at` included. A plain page
    /// keeps the bare list shape.
    #[test]
    fn the_api_page_says_where_to_read_on_from() {
        let plain = serde_json::to_value(result_page(crate::gather::GatherResult::new(
            Vec::new(),
            25,
            1,
            10,
        )))
        .unwrap();
        assert_eq!(
            plain,
            serde_json::json!({"data": [], "total": 25, "page": 1, "per_page": 10})
        );

        let anchored = crate::gather::GatherResult::new(Vec::new(), 1010, 101, 10)
            .with_access_paging(
                true,
                Some(102),
                None,
                [(102, "1010.ab.0.cd".to_string())].into_iter().collect(),
            );
        let body = serde_json::to_value(result_page(anchored)).unwrap();
        assert_eq!(body["total_is_lower_bound"], true, "{body}");
        assert_eq!(
            body["next"],
            serde_json::json!({"page": 102, "page_at": "1010.ab.0.cd"}),
            "{body}"
        );

        let counted_on = crate::gather::GatherResult::new(Vec::new(), 1000, 100, 10)
            .with_access_paging(true, Some(101), None, Default::default());
        let body = serde_json::to_value(result_page(counted_on)).unwrap();
        assert_eq!(body["next"], serde_json::json!({"page": 101}), "{body}");

        let retry = crate::gather::GatherResult::new(Vec::new(), 1000, 150, 10)
            .with_access_capped(true)
            .with_access_paging(
                true,
                Some(150),
                Some("0.-.2000.cd".to_string()),
                Default::default(),
            );
        let body = serde_json::to_value(result_page(retry)).unwrap();
        assert_eq!(body["access_capped"], true, "{body}");
        assert_eq!(
            body["next"],
            serde_json::json!({"page": 150, "page_at": "0.-.2000.cd"}),
            "{body}"
        );

        let last = crate::gather::GatherResult::new(Vec::new(), 1000, 100, 10).with_access_paging(
            true,
            None,
            None,
            Default::default(),
        );
        let body = serde_json::to_value(result_page(last)).unwrap();
        assert!(body.get("next").is_none(), "{body}");
    }

    fn nums(list: &[serde_json::Value]) -> Vec<String> {
        list.iter().map(|v| v.to_string()).collect()
    }

    #[test]
    fn empty_when_total_zero() {
        assert!(compute_page_list(0, 0).is_empty());
        assert!(compute_page_list(1, 0).is_empty());
    }

    #[test]
    fn single_page() {
        assert_eq!(nums(&compute_page_list(1, 1)), vec!["1"]);
    }

    #[test]
    fn no_page_zero_near_start() {
        // current=1, window=2 would produce 0 without the max(1) clamp
        let pages = compute_page_list(1, 10);
        let first = pages.first().unwrap().as_u64();
        assert_eq!(first, Some(1), "first page must be 1, got {pages:?}");
    }

    #[test]
    fn ellipsis_in_middle() {
        // pages 1..10, current=5 → [1, "...", 3, 4, 5, 6, 7, "...", 10]
        let pages = compute_page_list(5, 10);
        let s = nums(&pages);
        assert!(
            s.contains(&"\"...\"".to_string()),
            "expected ellipsis: {s:?}"
        );
        assert!(s.contains(&"1".to_string()));
        assert!(s.contains(&"10".to_string()));
        assert!(s.contains(&"5".to_string()));
    }

    #[test]
    fn no_ellipsis_when_contiguous() {
        // pages 1..5, current=3 → [1,2,3,4,5] no gaps
        let pages = compute_page_list(3, 5);
        let s = nums(&pages);
        assert!(
            !s.contains(&"\"...\"".to_string()),
            "unexpected ellipsis: {s:?}"
        );
        assert_eq!(s, vec!["1", "2", "3", "4", "5"]);
    }

    #[test]
    fn near_end_no_page_beyond_total() {
        let pages = compute_page_list(10, 10);
        let max = pages.iter().filter_map(|v| v.as_u64()).max().unwrap_or(0);
        assert_eq!(max, 10);
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Language context tests
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
mod language_context_tests {
    use super::overlay_language;

    #[test]
    fn none_in_the_default_language() {
        assert_eq!(overlay_language("en", "en", true), None);
    }

    #[test]
    fn some_in_another_language_with_translation_on() {
        assert_eq!(overlay_language("fr", "en", true), Some("fr".to_string()));
    }

    /// Without the plugin a listing is in the default language.
    #[test]
    fn none_in_another_language_with_translation_off() {
        assert_eq!(overlay_language("fr", "en", false), None);
    }
}

// ─────────────────────────────────────────────────────────────────────────────
// Widget render tests
// ─────────────────────────────────────────────────────────────────────────────

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod widget_tests {
    use super::{
        Arc, MORE_OPTIONS_NOTICE, OptionValues, WidgetPreloadData, collect_exposed_filters,
        exposed_filter_form, option_key,
    };
    use crate::gather::{
        ExposedWidget, FilterOperator, FilterValue, GatherQuery, QueryDefinition, QueryDisplay,
        QueryFilter,
    };
    use crate::models::{Tag, TagWithDepth};
    use std::collections::HashMap;
    use uuid::Uuid;

    // ── Helpers ───────────────────────────────────────────────────────

    fn make_query(filters: Vec<QueryFilter>) -> GatherQuery {
        GatherQuery {
            query_id: "test_q".to_string(),
            label: "Test Query".to_string(),
            description: None,
            definition: QueryDefinition {
                filters,
                ..Default::default()
            },
            display: QueryDisplay::default(),
            plugin: "test".to_string(),
            created: 0,
            changed: 0,
        }
    }

    fn make_filter(field: &str, widget: ExposedWidget, label: &str) -> QueryFilter {
        QueryFilter {
            table_alias: None,
            field: field.to_string(),
            operator: FilterOperator::Equals,
            value: FilterValue::Null(()),
            exposed: true,
            exposed_label: Some(label.to_string()),
            widget,
        }
    }

    fn make_tag(label: &str, depth: i32) -> TagWithDepth {
        TagWithDepth {
            tag: Tag {
                id: Uuid::nil(),
                category_id: "topic".to_string(),
                label: label.to_string(),
                description: None,
                slug: None,
                weight: 0,
                created: 0,
                changed: 0,
            },
            depth,
        }
    }

    fn option_values(values: Vec<String>, more: bool) -> Arc<OptionValues> {
        Arc::new(OptionValues { values, more })
    }

    fn some_values(values: &[&str]) -> Arc<OptionValues> {
        option_values(values.iter().map(|v| v.to_string()).collect(), false)
    }

    fn empty_preload() -> WidgetPreloadData {
        WidgetPreloadData {
            category_options: HashMap::new(),
            dynamic_options: HashMap::new(),
            list_options: HashMap::new(),
        }
    }

    /// The exposed filter form as the real templates draw it, so these check
    /// the markup a browser gets; empty when the query exposes no filter.
    fn render_exposed_filter_form(
        query: &GatherQuery,
        values: &HashMap<String, String>,
        base_path: &str,
        preload: &WidgetPreloadData,
    ) -> String {
        let Some(form) = exposed_filter_form(query, values, base_path, preload, None) else {
            return String::new();
        };
        let templates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates");
        crate::theme::ThemeEngine::new(&[templates], None, Default::default())
            .unwrap()
            .render_form(&form)
            .unwrap()
    }

    #[test]
    fn the_form_is_a_get_pipeline_form_to_the_listing() {
        let query = make_query(vec![make_filter("title", ExposedWidget::Text, "Title")]);
        let html =
            render_exposed_filter_form(&query, &HashMap::new(), "/conferences", &empty_preload());
        assert!(
            html.contains(
                r#"<form id="gather_exposed_filters" action="/conferences" method="get""#
            ),
            "{html}"
        );
        assert!(html.contains("data-form-pipeline"), "{html}");
        assert!(
            !html.contains("_token"),
            "a GET form carries no token: {html}"
        );
        assert!(html.contains(r#"href="/conferences" class="btn btn--secondary">Clear"#));
        assert!(html.contains("Apply"), "{html}");
    }

    // ── Boolean widget ────────────────────────────────────────────────

    #[test]
    fn boolean_widget_renders_select_with_three_options() {
        let query = make_query(vec![make_filter(
            "field_online",
            ExposedWidget::Boolean,
            "Online Only",
        )]);
        let html =
            render_exposed_filter_form(&query, &HashMap::new(), "/gather/test_q", &empty_preload());
        assert!(html.contains("<select"), "expected <select>: {html}");
        assert!(
            html.contains("<option value=\"\">"),
            "expected the empty (any) choice: {html}"
        );
        assert!(html.contains(">Yes<"), "expected Yes option: {html}");
        assert!(html.contains(">No<"), "expected No option: {html}");
        // No option should be pre-selected when value is empty
        assert!(!html.contains("selected"), "unexpected selected: {html}");
    }

    #[test]
    fn boolean_widget_preselects_yes_when_value_is_true() {
        let query = make_query(vec![make_filter(
            "field_online",
            ExposedWidget::Boolean,
            "Online Only",
        )]);
        let mut values = HashMap::new();
        values.insert("field_online".to_string(), "true".to_string());

        let html = render_exposed_filter_form(&query, &values, "/gather/test_q", &empty_preload());
        assert!(
            html.contains("value=\"true\" selected"),
            "expected Yes selected: {html}"
        );
        assert!(
            !html.contains("value=\"false\" selected"),
            "false should not be selected: {html}"
        );
    }

    #[test]
    fn boolean_widget_preselects_no_when_value_is_false() {
        let query = make_query(vec![make_filter(
            "field_online",
            ExposedWidget::Boolean,
            "Online Only",
        )]);
        let mut values = HashMap::new();
        values.insert("field_online".to_string(), "false".to_string());

        let html = render_exposed_filter_form(&query, &values, "/gather/test_q", &empty_preload());
        assert!(
            html.contains("value=\"false\" selected"),
            "expected No selected: {html}"
        );
    }

    // ── CategorySelect widget ──────────────────────────────────────────

    #[test]
    fn category_select_renders_options_from_preload() {
        let query = make_query(vec![make_filter(
            "field_topics",
            ExposedWidget::CategorySelect {
                category: "topic".to_string(),
            },
            "Topic",
        )]);
        let mut preload = empty_preload();
        preload.category_options.insert(
            option_key("field_topics", "topic"),
            vec![make_tag("Science", 0), make_tag("Physics", 1)],
        );

        let html = render_exposed_filter_form(&query, &HashMap::new(), "/gather/test_q", &preload);
        assert!(html.contains("<select"), "expected <select>: {html}");
        assert!(
            html.contains("<option value=\"\">"),
            "expected the empty (any) choice: {html}"
        );
        assert!(html.contains("Science"), "expected Science: {html}");
        assert!(html.contains("Physics"), "expected Physics: {html}");
    }

    #[test]
    fn category_select_indents_child_terms() {
        let query = make_query(vec![make_filter(
            "field_topics",
            ExposedWidget::CategorySelect {
                category: "topic".to_string(),
            },
            "Topic",
        )]);
        let mut preload = empty_preload();
        preload.category_options.insert(
            option_key("field_topics", "topic"),
            vec![make_tag("Root", 0), make_tag("Child", 1)],
        );

        let html = render_exposed_filter_form(&query, &HashMap::new(), "/gather/test_q", &preload);

        // Depth-0 term must have no leading non-breaking spaces.
        let nbsp2 = "\u{00a0}\u{00a0}";
        assert!(
            !html.contains(&format!("{nbsp2}Root")),
            "depth-0 term should not be indented: {html}"
        );

        // Depth-1 term must be prefixed with exactly 2 non-breaking spaces,
        // NOT 4 (which would indicate the double-indent bug).
        let nbsp4 = "\u{00a0}\u{00a0}\u{00a0}\u{00a0}";
        assert!(
            html.contains(&format!("{nbsp2}Child")),
            "depth-1 term should have 2-nbsp indent: {html}"
        );
        assert!(
            !html.contains(&format!("{nbsp4}Child")),
            "depth-1 term must not have 4-nbsp (double-indent bug): {html}"
        );
    }

    #[test]
    fn category_select_renders_any_when_preload_empty() {
        let query = make_query(vec![make_filter(
            "field_topics",
            ExposedWidget::CategorySelect {
                category: "topic".to_string(),
            },
            "Topic",
        )]);
        // No entries in preload — category not loaded
        let html =
            render_exposed_filter_form(&query, &HashMap::new(), "/gather/test_q", &empty_preload());
        assert!(html.contains("<select"), "expected <select>: {html}");
        assert!(
            html.contains("<option value=\"\">"),
            "expected the empty (any) choice: {html}"
        );
    }

    // ── DynamicOptions widget ─────────────────────────────────────────

    #[test]
    fn dynamic_options_renders_select_below_threshold() {
        let query = make_query(vec![make_filter(
            "field_country",
            ExposedWidget::DynamicOptions {
                source_field: "fields.field_country".to_string(),
                autocomplete_threshold: 30,
            },
            "Country",
        )]);
        let mut preload = empty_preload();
        // 3 values — well below threshold of 30
        preload.dynamic_options.insert(
            option_key("field_country", "fields.field_country"),
            some_values(&["Germany", "Spain", "USA"]),
        );

        let html = render_exposed_filter_form(&query, &HashMap::new(), "/gather/test_q", &preload);
        assert!(html.contains("<select"), "expected <select>: {html}");
        assert!(!html.contains("<datalist"), "unexpected <datalist>: {html}");
        assert!(html.contains("Germany"), "expected Germany: {html}");
    }

    #[test]
    fn dynamic_options_renders_datalist_above_threshold() {
        let values: Vec<String> = (1..=31).map(|i| format!("Country{i}")).collect();

        let query = make_query(vec![make_filter(
            "field_country",
            ExposedWidget::DynamicOptions {
                source_field: "fields.field_country".to_string(),
                autocomplete_threshold: 30,
            },
            "Country",
        )]);
        let mut preload = empty_preload();
        preload.dynamic_options.insert(
            option_key("field_country", "fields.field_country"),
            option_values(values, false),
        );

        let html = render_exposed_filter_form(&query, &HashMap::new(), "/gather/test_q", &preload);
        assert!(html.contains("<datalist"), "expected <datalist>: {html}");
        assert!(
            html.contains("Country1"),
            "expected option Country1: {html}"
        );
    }

    #[test]
    fn a_filter_with_more_values_than_it_lists_says_so() {
        let limit = crate::gather::GatherService::DISTINCT_VALUES_LIMIT;
        assert!(MORE_OPTIONS_NOTICE.contains(&limit.to_string()));
        let query = |autocomplete_threshold| {
            make_query(vec![make_filter(
                "field_country",
                ExposedWidget::DynamicOptions {
                    source_field: "fields.field_country".to_string(),
                    autocomplete_threshold,
                },
                "Country",
            )])
        };
        let values: Vec<String> = (0..limit).map(|i| format!("Country{i:03}")).collect();
        for (threshold, more) in [(30, true), (500, true), (30, false), (500, false)] {
            let mut preload = empty_preload();
            preload.dynamic_options.insert(
                option_key("field_country", "fields.field_country"),
                option_values(values.clone(), more),
            );
            let html = render_exposed_filter_form(
                &query(threshold),
                &HashMap::new(),
                "/gather/test_q",
                &preload,
            );
            assert_eq!(html.contains(MORE_OPTIONS_NOTICE), more, "{html}");
        }
    }

    #[test]
    fn dynamic_options_preselects_current_value_in_select() {
        let query = make_query(vec![make_filter(
            "field_country",
            ExposedWidget::DynamicOptions {
                source_field: "fields.field_country".to_string(),
                autocomplete_threshold: 30,
            },
            "Country",
        )]);
        let mut preload = empty_preload();
        preload.dynamic_options.insert(
            option_key("field_country", "fields.field_country"),
            some_values(&["Germany", "Spain"]),
        );
        let mut values = HashMap::new();
        values.insert("field_country".to_string(), "Spain".to_string());

        let html = render_exposed_filter_form(&query, &values, "/gather/test_q", &preload);
        assert!(
            html.contains("value=\"Spain\" selected"),
            "expected Spain selected: {html}"
        );
        assert!(
            !html.contains("value=\"Germany\" selected"),
            "Germany should not be selected: {html}"
        );
    }

    // ── Text widget (default) ─────────────────────────────────────────

    #[test]
    fn text_widget_renders_input() {
        let query = make_query(vec![make_filter("title", ExposedWidget::Text, "Title")]);
        let html =
            render_exposed_filter_form(&query, &HashMap::new(), "/gather/test_q", &empty_preload());
        assert!(
            html.contains("type=\"text\""),
            "expected text input: {html}"
        );
        assert!(!html.contains("<select"), "unexpected <select>: {html}");
    }

    // ── collect_exposed_filters ───────────────────────────────────────

    #[test]
    fn collect_exposed_filters_returns_widget_type() {
        let query = make_query(vec![
            make_filter("field_online", ExposedWidget::Boolean, "Online Only"),
            make_filter(
                "field_topics",
                ExposedWidget::CategorySelect {
                    category: "topic".to_string(),
                },
                "Topic",
            ),
            make_filter("title", ExposedWidget::Text, "Title"),
        ]);

        let filters = collect_exposed_filters(&query, &empty_preload());
        assert_eq!(filters.len(), 3);

        assert_eq!(filters[0]["widget_type"], "boolean");
        assert_eq!(filters[0]["field"], "field_online");
        assert_eq!(filters[0]["label"], "Online Only");

        assert_eq!(filters[1]["widget_type"], "category_select");
        assert_eq!(filters[2]["widget_type"], "text");
    }

    #[test]
    fn collect_exposed_filters_skips_non_exposed() {
        let mut filter = make_filter("hidden", ExposedWidget::Boolean, "Hidden");
        filter.exposed = false;
        let query = make_query(vec![filter]);

        let filters = collect_exposed_filters(&query, &empty_preload());
        assert!(filters.is_empty());
    }

    #[test]
    fn collect_exposed_filters_dynamic_options_includes_is_autocomplete() {
        let query = make_query(vec![make_filter(
            "field_country",
            ExposedWidget::DynamicOptions {
                source_field: "fields.field_country".to_string(),
                autocomplete_threshold: 2,
            },
            "Country",
        )]);
        let mut preload = empty_preload();
        // 3 values > threshold of 2 → autocomplete mode
        preload.dynamic_options.insert(
            option_key("field_country", "fields.field_country"),
            some_values(&["A", "B", "C"]),
        );

        let filters = collect_exposed_filters(&query, &preload);
        assert_eq!(filters[0]["widget_type"], "dynamic_options");
        assert_eq!(filters[0]["is_autocomplete"], true);
    }

    #[test]
    fn render_form_empty_when_no_exposed_filters() {
        // A query with only non-exposed filters should produce an empty string
        let mut filter = make_filter("status", ExposedWidget::Text, "Status");
        filter.exposed = false;
        let query = make_query(vec![filter]);

        let html =
            render_exposed_filter_form(&query, &HashMap::new(), "/gather/test_q", &empty_preload());
        assert!(html.is_empty(), "expected empty string, got: {html}");
    }
}
