//! Search route handlers.

use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use tera::Context;
use uuid::Uuid;

use tower_sessions::Session;

use crate::content::ACCESS_CONTENT;
use crate::models::UrlAlias;
use crate::pagination::{Page, PageParams};
use crate::routes::helpers::{read_stages, session_stage};
use crate::state::AppState;
use crate::tap::UserContext;

/// Create the search router.
pub fn router() -> Router<AppState> {
    Router::new().route("/search", get(search_html))
}

/// The search JSON API, under `/api/v1` ([`super::api`]).
///
/// `GET /api/v1/search` is the one JSON search: the unversioned
/// `/api/search` is its deprecated alias, answered by the same handler.
pub fn api() -> super::api::ApiRoutes {
    use super::api::doc;
    super::api::ApiRoutes::new("search")
        .get(
            "/search",
            search_json,
            doc("Full-text search across content")
                .query("q", "Search query; an empty one answers an empty page")
                .paged(SEARCH_PER_PAGE, SEARCH_MAX_PER_PAGE)
                .describe(
                    "Searches Live, or for a holder of `use stages` the session's stage \
                     with Live beneath it, and returns only what the caller may view. Asks \
                     for `search content` and `access content`; refuses the same way either \
                     is missing.",
                )
                .alias(),
        )
        .post(
            "/search/log",
            log_browser_search,
            doc("Count a search the browser ran in Pagefind (analytics beacon)").alias(),
        )
}

/// The permission both search routes ask for (B160). Drupal's name for it, so
/// a migrated role keeps or lacks it as it did.
pub const SEARCH_PERMISSION: &str = "search content";

/// Whether `viewer` may search at all (B248): both routes ask for
/// [`SEARCH_PERMISSION`] and [`ACCESS_CONTENT`], and refuse with the same
/// answer whichever is missing, because a viewer without `access content`
/// cannot view a result either way. An administrator holds both implicitly
/// through [`UserContext::can`].
fn may_search(viewer: &UserContext) -> bool {
    viewer.can(SEARCH_PERMISSION) && viewer.can(ACCESS_CONTENT)
}

/// The id of the site search form, on the search page and on the page-not-found
/// page.
pub const SEARCH_FORM_ID: &str = "search_form";

/// The site search form (B83c): a GET form to `/search` holding `field` as
/// its search field `q` (an `input("search")`, labelled as its page needs),
/// with a Search button. The search page and the page-not-found page each
/// build it through the form pipeline; as a GET form it carries no token and
/// saves nothing.
pub fn search_form(field: crate::form::FormElement) -> crate::form::Form {
    use crate::form::{Form, FormElement};
    let action = format!("{}/search", crate::i18n::request_language_prefix());
    Form::new(SEARCH_FORM_ID)
        .method("get")
        .action(action)
        .element("q", field.weight(0))
        .element("op", FormElement::submit("Search").weight(1))
}

/// Default page size of the JSON search.
const SEARCH_PER_PAGE: i64 = 10;

/// Largest page size of the JSON search.
const SEARCH_MAX_PER_PAGE: i64 = 50;

/// Longest query the beacon accepts, in bytes, before normalization.
const MAX_BEACON_QUERY_BYTES: usize = 500;

/// Largest request body the beacon reads, in bytes.
const MAX_BEACON_BODY_BYTES: usize = 4096;

/// Largest result count the beacon accepts.
const MAX_BEACON_RESULTS: i64 = 100_000;

/// A search the browser ran in Pagefind, reported for analytics.
#[derive(Debug, Deserialize)]
struct SearchLog {
    query: String,
    results: i64,
}

/// `POST /api/v1/search/log`: count a browser search.
///
/// Browser searches run entirely in Pagefind and never reach the server, so
/// `scolta.js` reports each one here with `navigator.sendBeacon`, once, after
/// its results render. Validated, counted in memory, answered 204; nothing
/// touches the database. No CSRF token: the request changes nothing a visitor
/// owns, and the rate limiter files it under its own `search_log` bucket.
async fn log_browser_search(
    State(state): State<AppState>,
    request: axum::extract::Request,
) -> Response {
    // The origin is judged from the headers alone, before the body is read, so
    // a cross-site post costs nothing and always answers 403.
    if !beacon_origin_ok(request.headers(), request.uri()) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(bytes) = axum::body::to_bytes(request.into_body(), MAX_BEACON_BODY_BYTES).await else {
        return crate::error::AppError::bad_request("body is too large").into_response();
    };
    let Ok(body) = serde_json::from_slice::<SearchLog>(&bytes) else {
        return crate::error::AppError::bad_request("body must be JSON with query and results")
            .into_response();
    };
    if body.query.len() > MAX_BEACON_QUERY_BYTES {
        return crate::error::AppError::bad_request("query is too long").into_response();
    }
    let Ok(results) = u64::try_from(body.results) else {
        return crate::error::AppError::bad_request("results must not be negative").into_response();
    };
    if body.results > MAX_BEACON_RESULTS {
        return crate::error::AppError::bad_request("results is out of range").into_response();
    }
    let settings = crate::search::SearchSettings::load(state.db(), state.cache()).await;
    state
        .search()
        .analytics()
        .record(&settings, &body.query, results);
    StatusCode::NO_CONTENT.into_response()
}

/// Whether a beacon post came from this site's own pages.
///
/// A present `Sec-Fetch-Site` must say `same-origin` or `none`. Without it
/// (an older browser), a present `Origin` must name the request's `Host`. A
/// request with neither header is accepted so old browsers still count. This
/// stops other sites making their visitors' browsers post invented queries
/// into this site's search report; it does not stop a script calling the
/// endpoint directly, which can send any headers it likes.
fn beacon_origin_ok(headers: &HeaderMap, uri: &axum::http::Uri) -> bool {
    if let Some(site) = headers.get("sec-fetch-site") {
        return matches!(site.to_str(), Ok("same-origin" | "none"));
    }
    let Some(origin) = headers.get(header::ORIGIN) else {
        return true;
    };
    let Some(origin) = origin.to_str().ok() else {
        return false;
    };
    let authority = origin
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(origin);
    // HTTP/2 carries the host as the request's authority, with no `Host`
    // header.
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .or_else(|| uri.authority().map(|a| a.as_str()));
    host.is_some_and(|host| host.eq_ignore_ascii_case(authority))
}

/// Search query parameters.
#[derive(Debug, Deserialize)]
pub struct SearchQuery {
    /// Search query string.
    pub q: Option<String>,
    /// Page number (1-indexed).
    #[serde(default = "default_page")]
    pub page: i64,
    /// Results per page.
    #[serde(default = "default_limit")]
    pub limit: i64,
}

fn default_page() -> i64 {
    1
}

fn default_limit() -> i64 {
    10
}

/// Single search result in JSON format.
#[derive(Debug, Serialize)]
pub struct SearchResultJson {
    pub id: Uuid,
    #[serde(rename = "type")]
    pub item_type: String,
    pub title: String,
    pub rank: f32,
    pub snippet: Option<String>,
    pub url: String,
}

/// A search result as the HTML page's template sees it: [`crate::search::SearchResult`]
/// plus `url`, the item's canonical address (its alias when it has one,
/// `/item/{id}` otherwise, both prefixed for the page's language), resolved
/// once for the whole page of results
/// ([`UrlAlias::canonical_urls_for_ids`]), never one lookup per result.
#[derive(Debug, Serialize)]
struct SearchResultView {
    /// The result drawn through the `search_result` lens.
    html: String,
    id: Uuid,
    item_type: String,
    title: String,
    rank: f32,
    snippet: Option<String>,
    url: String,
}

/// HTML search page.
async fn search_html(
    State(state): State<AppState>,
    session: Session,
    Query(params): Query<SearchQuery>,
) -> Response {
    let query = params.q.clone().unwrap_or_default();
    // The JSON route bound, kept here too: a longer query is refused with the page and a message, nothing searched or echoed.
    let too_long = query.len() > crate::search::MAX_QUERY_LENGTH;
    let query = if too_long { String::new() } else { query };
    // The same saturating window the JSON route uses: a huge `page` cannot
    // wrap the offset negative.
    let window = crate::pagination::PageParams {
        page: Some(params.page),
        per_page: Some(params.limit),
        ..Default::default()
    }
    .window(SEARCH_PER_PAGE, SEARCH_MAX_PER_PAGE);
    let (page, limit, offset) = (window.page, window.per_page, window.offset);

    // Live, or the session's stage with Live beneath it for a holder of
    // `use stages`: the one resolver every read path uses.
    let viewer = crate::routes::item::get_user_context(&session, &state).await;
    if !may_search(&viewer) {
        return super::helpers::render_forbidden("You are not allowed to search this site.");
    }
    let stage_ids = read_stages(&state, &viewer, session_stage(&session).await).await;
    // The one statement of what this viewer may be shown (B248): the count
    // and the page below are both built from it, so they agree by
    // construction.
    // A query that is too long searches nothing, so it builds no visibility.
    // Execute search (not for a query that is too long)
    let searched = if too_long {
        Ok(crate::search::SearchResults {
            query: String::new(),
            results: Vec::new(),
            total: 0,
            offset,
            limit,
            no_terms: false,
        })
    } else {
        let visibility = state.items().search_visibility(&viewer, &stage_ids).await;
        state
            .search()
            .search(&query, &visibility, limit, offset)
            .await
    };
    let mut results = match searched {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "search failed");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Html("Search error".to_string()),
            )
                .into_response();
        }
    };

    // A search page lists items the same way a gather listing does: an edit
    // to any item must be able to purge a cached copy, whether or not that
    // edit changes this query's results (B303).
    crate::edge_cache::tags::record_items();

    // FR-8 Story 3.7 — route result rows through the shared access seam: drop
    // items the viewer cannot see and redact restricted-field snippets.
    results.results = state
        .items()
        .filter_search_results(results.results, &viewer)
        .await;

    // Calculate pagination
    let total_pages = (results.total + limit - 1) / limit;

    // Each result's address: its alias when it has one, `/item/{id}`
    // otherwise, one query for the whole page of results (never one per
    // result), the same resolver `resolve_row_urls` already uses for a
    // gather row.
    let language = crate::i18n::request_language().unwrap_or_else(|| state.default_language());
    let ids: Vec<String> = results.results.iter().map(|r| r.id.to_string()).collect();
    let urls = UrlAlias::canonical_urls_for_ids(state.db(), &ids, &stage_ids, &language).await;
    // Each result drawn through the `search_result` lens: its title linked,
    // the highlighted snippet as its excerpt, its type and its date, from
    // the result row (the snippet was redacted above for a field the viewer
    // may not see). A type whose lens a site builder gave item fields has
    // its results' items loaded, one batch for the page, each cut by the
    // viewer's item and field access; the generated lens reads no field and
    // loads nothing.
    let mut fields_of: HashMap<Uuid, serde_json::Value> = HashMap::new();
    let types_with_fields: std::collections::HashSet<String> = results
        .results
        .iter()
        .map(|r| r.item_type.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .filter(|item_type| {
            let definitions = state
                .content_types()
                .get(item_type)
                .map(|t| t.fields.clone())
                .unwrap_or_default();
            crate::display::store::resolve(
                item_type,
                crate::display::lens::SEARCH_RESULT,
                &definitions,
            )
            .config
            .fields
            .iter()
            .any(|f| crate::display::lens::pseudo_type(&f.field, &definitions).is_none())
        })
        .collect();
    if !types_with_fields.is_empty() {
        let ids: Vec<Uuid> = results
            .results
            .iter()
            .filter(|r| types_with_fields.contains(&r.item_type))
            .map(|r| r.id)
            .collect();
        let items = state.items().load_many(&ids).await.unwrap_or_default();
        for item in state.items().filter_viewable(items, &viewer, "view").await {
            fields_of.insert(item.id, item.fields);
        }
    }
    let mut type_labels: HashMap<String, String> = HashMap::new();
    let rows: Vec<crate::display::listing::Row> = results
        .results
        .iter()
        .map(|r| {
            let url = urls
                .get(&r.id.to_string())
                .cloned()
                .unwrap_or_else(|| format!("/item/{}", r.id));
            let type_label = type_labels
                .entry(r.item_type.clone())
                .or_insert_with(|| {
                    state
                        .content_types()
                        .get(&r.item_type)
                        .map(|t| t.label.clone())
                        .unwrap_or_else(|| r.item_type.clone())
                })
                .clone();
            crate::display::listing::Row {
                id: Some(r.id),
                item_type: r.item_type.clone(),
                title: r.title.clone(),
                fields: fields_of
                    .remove(&r.id)
                    .unwrap_or_else(|| serde_json::Value::Object(serde_json::Map::new())),
                meta: crate::display::plan::ItemMeta {
                    url: Some(url),
                    created: Some(r.created),
                    changed: None,
                    author: None,
                    type_label: Some(type_label),
                    excerpt: r.snippet.clone(),
                },
                files: HashMap::new(),
            }
        })
        .collect();
    let options = crate::display::listing::Options::new(
        crate::display::lens::SEARCH_RESULT,
        &language,
        &stage_ids,
    );
    let drawn = crate::display::listing::render(&state, &viewer, rows, options).await;
    let display_behaviours = drawn.scripts();
    let drawn_rows: HashMap<Uuid, String> = drawn
        .rows
        .into_iter()
        .filter_map(|row| Some((row.id?, row.html)))
        .collect();
    let result_views: Vec<SearchResultView> = results
        .results
        .into_iter()
        .map(|r| {
            let url = urls
                .get(&r.id.to_string())
                .cloned()
                .unwrap_or_else(|| format!("/item/{}", r.id));
            SearchResultView {
                html: drawn_rows.get(&r.id).cloned().unwrap_or_default(),
                id: r.id,
                item_type: r.item_type,
                title: r.title,
                rank: r.rank,
                snippet: r.snippet,
                url,
            }
        })
        .collect();

    // The search box again, through the form pipeline.
    let form = search_form(
        crate::form::FormElement::input("search")
            .default_value(query.clone())
            .placeholder("Search...")
            .attribute("aria-label", "Search"),
    )
    .attribute("class", "search-form");
    let search_form = match super::admin_form::render_as(&state, &session, &viewer, form, &[]).await
    {
        Ok(html) => html,
        Err(refusal) => return refusal,
    };

    // Build template context
    let mut context = Context::new();
    context.insert("search_form", &search_form);
    context.insert("query", &query);
    context.insert("query_too_long", &too_long);
    context.insert("max_query_length", &crate::search::MAX_QUERY_LENGTH);
    // Each snippet is already HTML, escaped exactly once by
    // `crate::search::snippet::render`; the template prints it `| safe`.
    context.insert("results", &result_views);
    context.insert("display_behaviours", &display_behaviours);
    let total = results.total;
    context.insert("total", &total);
    // A query with no word left to search for (`a`, `it's`, `&`): the page
    // says so instead of only "no results".
    context.insert("no_terms", &(results.no_terms && !query.trim().is_empty()));
    context.insert("page", &page);
    context.insert("limit", &limit);
    context.insert("total_pages", &total_pages);
    context.insert("has_prev", &(page > 1));
    context.insert("has_next", &(page < total_pages));
    context.insert("prev_page", &(page - 1));
    context.insert("next_page", &page.saturating_add(1));

    // Inject site context for page layout (header, nav, footer)
    super::helpers::inject_site_context(&state, &session, &mut context, "/search").await;

    // The browser's ranking and AI settings, from the one settings model (read
    // through the cache). The site name comes from the context just injected
    // rather than a second read.
    let site_name = context
        .get("site_name")
        .and_then(|v| v.as_str())
        .unwrap_or("Trovato")
        .to_string();
    let settings = crate::search::SearchSettings::load(state.db(), state.cache()).await;
    let mut scolta = settings.scolta_config(&site_name);
    // The AI switch (B409b), as the site context just read it: with search AI
    // off the browser asks for no expansion, summary or follow up.
    let search_ai = context
        .get("ai_allowed")
        .and_then(|allowed| allowed.get("search"))
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    if !search_ai {
        scolta.scoring.ai_expand_query = false;
        scolta.scoring.ai_summarize = false;
        scolta.scoring.ai_max_followups = 0;
    }
    context.insert("scolta_config", &scolta);
    // In `host` tenancy mode there is no static index to load (hosted
    // tenancy part 6): the page is the server's results, filtered to the
    // request's blog, and the browser search is not started.
    context.insert(
        "static_index",
        &!crate::cron::static_index_off(state.runtime().tenant_resolution),
    );

    // Render template
    match state.theme().tera().render("search.html", &context) {
        Ok(html) if too_long => (StatusCode::BAD_REQUEST, Html(html)).into_response(),
        Ok(html) => Html(html).into_response(),
        Err(e) => {
            tracing::error!(error = ?e, "failed to render search template");
            super::helpers::render_server_error("Search results could not be displayed.")
        }
    }
}

/// JSON search endpoint: `GET /api/v1/search?q=…&page=…&per_page=…`.
///
/// One page of [`SearchResultJson`] in the API's list shape. An empty `q`
/// answers an empty page without searching.
async fn search_json(
    State(state): State<AppState>,
    session: Session,
    Query(params): Query<SearchJsonQuery>,
    Query(paging): Query<PageParams>,
) -> Response {
    let window = paging.window(SEARCH_PER_PAGE, SEARCH_MAX_PER_PAGE);
    let query = params.q.unwrap_or_default();
    if query.len() > crate::search::MAX_QUERY_LENGTH {
        return crate::error::AppError::bad_request(format!(
            "q exceeds maximum length of {} characters",
            crate::search::MAX_QUERY_LENGTH
        ))
        .into_response();
    }
    if query.trim().is_empty() {
        return Json(Page::<SearchResultJson>::empty(window)).into_response();
    }

    // Live, or the session's stage with Live beneath it for a holder of
    // `use stages`: the one resolver every read path uses.
    let viewer = crate::routes::item::get_user_context(&session, &state).await;
    if !may_search(&viewer) {
        return super::helpers::refusal_for(
            &viewer,
            format!("Permission required: {SEARCH_PERMISSION}"),
        )
        .into_response();
    }
    let stage_ids = read_stages(&state, &viewer, session_stage(&session).await).await;
    // The one statement of what this viewer may be shown (B248): the count
    // and the page below are both built from it, so they agree by
    // construction.
    let visibility = state.items().search_visibility(&viewer, &stage_ids).await;

    // Execute search
    let mut results = match state
        .search()
        .search(&query, &visibility, window.per_page, window.offset)
        .await
    {
        Ok(r) => r,
        Err(e) => {
            tracing::error!(error = %e, "search failed");
            return crate::error::AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Search failed",
            )
            .into_response();
        }
    };

    // FR-8 Story 3.7 — route result rows through the shared access seam.
    results.results = state
        .items()
        .filter_search_results(results.results, &viewer)
        .await;

    // A snippet is HTML (text escaped once, `<mark>` around the matches),
    // built by `crate::search::snippet::render`.
    let data = results
        .results
        .into_iter()
        .map(|r| SearchResultJson {
            url: format!("/item/{}", r.id),
            id: r.id,
            item_type: r.item_type,
            title: r.title,
            rank: r.rank,
            snippet: r.snippet,
        })
        .collect();
    Json(Page::new(
        data,
        u64::try_from(results.total).unwrap_or(0),
        window,
    ))
    .into_response()
}

/// The JSON search's own parameter; the page comes from [`PageParams`].
#[derive(Debug, Deserialize)]
struct SearchJsonQuery {
    q: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn holding(perms: &[&str]) -> UserContext {
        UserContext::authenticated(
            Uuid::now_v7(),
            perms.iter().map(|p| (*p).to_string()).collect(),
        )
    }

    /// B248 — both permissions are required; either alone is refused the same
    /// way neither is.
    #[test]
    fn may_search_needs_both_permissions() {
        assert!(!may_search(&holding(&[])));
        assert!(!may_search(&holding(&[SEARCH_PERMISSION])));
        assert!(!may_search(&holding(&[ACCESS_CONTENT])));
        assert!(may_search(&holding(&[SEARCH_PERMISSION, ACCESS_CONTENT])));
    }

    /// An administrator holds every permission implicitly through
    /// [`UserContext::can`], neither granted explicitly.
    #[test]
    fn may_search_admin_bypasses_both() {
        let admin = UserContext::administrator(Uuid::now_v7(), vec![]);
        assert!(may_search(&admin));
    }

    /// An anonymous visitor is judged the same way: the anonymous role's
    /// permissions, not an authenticated user's.
    #[test]
    fn may_search_anonymous_needs_both_too() {
        let mut anon = UserContext::anonymous();
        assert!(!may_search(&anon));
        anon.permissions = vec![SEARCH_PERMISSION.to_string()];
        assert!(!may_search(&anon));
        anon.permissions = vec![SEARCH_PERMISSION.to_string(), ACCESS_CONTENT.to_string()];
        assert!(may_search(&anon));
    }
}
