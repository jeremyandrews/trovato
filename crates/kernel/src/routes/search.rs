//! Search route handlers.

use axum::{
    Json, Router,
    extract::{Query, RawQuery, State},
    http::StatusCode,
    response::{Html, IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};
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
                .query(
                    "type",
                    "Only these content types; repeat it or give a comma list \
                     (`type=page&type=story`, `type=page,story`). A type the site does \
                     not have is ignored",
                )
                .query(
                    "sort",
                    "`relevance` (default), `newest`, `oldest` or `title`; anything else \
                     is `relevance`. Ties break on the item id, so paging is stable",
                )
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
pub(crate) fn may_search(viewer: &UserContext) -> bool {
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
/// owns, and the rate limiter files it under the `search` bucket.
async fn log_browser_search(
    State(state): State<AppState>,
    Json(body): Json<SearchLog>,
) -> Response {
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

/// The filter parameters of a search request (B257): `type`, repeated
/// (`type=page&type=story`) or a comma list (`type=page,story`) or both, and
/// `sort`. Read from the raw query because a derived `Query` takes one value
/// per name.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilterParams {
    /// Type names asked for, in order, without duplicates or empties.
    pub types: Vec<String>,
    /// The sort, [`crate::search::SearchSort::Relevance`] unless `sort` names
    /// another.
    pub sort: crate::search::SearchSort,
}

impl FilterParams {
    /// Parse the raw query string.
    pub fn parse(raw: Option<&str>) -> Self {
        let mut types: Vec<String> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut sort = None;
        for (key, value) in url::form_urlencoded::parse(raw.unwrap_or("").as_bytes()) {
            match key.as_ref() {
                "type" | "type[]" => {
                    for name in value.split(',').map(str::trim).filter(|n| !n.is_empty()) {
                        if seen.insert(name.to_string()) {
                            types.push(name.to_string());
                        }
                    }
                }
                "sort" if sort.is_none() => sort = Some(value.into_owned()),
                _ => {}
            }
        }
        Self {
            types,
            sort: crate::search::SearchSort::parse(sort.as_deref()),
        }
    }

    /// The backend filter: the types the site has (an unknown name is
    /// ignored, never an error), and the sort.
    ///
    /// # Errors
    ///
    /// When the site's types cannot be listed: a filtered search never
    /// widens to every type because a lookup failed.
    pub async fn to_filter(&self, state: &AppState) -> anyhow::Result<crate::search::SearchFilter> {
        Ok(crate::search::SearchFilter {
            types: state.search().known_types(&self.types).await?,
            item_ids: None,
            sort: self.sort,
        })
    }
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
    id: Uuid,
    item_type: String,
    title: String,
    rank: f32,
    snippet: Option<String>,
    url: String,
}

/// One content type in the search form's type filter.
#[derive(Debug, Serialize)]
struct TypeOption {
    name: String,
    label: String,
    checked: bool,
}

/// One sort in the search form's sort menu.
#[derive(Debug, Serialize)]
struct SortOption {
    value: &'static str,
    label: &'static str,
    selected: bool,
}

/// HTML search page.
async fn search_html(
    State(state): State<AppState>,
    session: Session,
    Query(params): Query<SearchQuery>,
    RawQuery(raw): RawQuery,
) -> Response {
    let query = params.q.clone().unwrap_or_default();
    let page = params.page.max(1);
    let limit = params.limit.clamp(1, 50);
    let offset = (page - 1) * limit;
    let filter_params = FilterParams::parse(raw.as_deref());

    // Live, or the session's stage with Live beneath it for a holder of
    // `use stages`: the one resolver every read path uses.
    let viewer = crate::routes::item::get_user_context(&session, &state).await;
    if !may_search(&viewer) {
        return super::helpers::render_forbidden("You are not allowed to search this site.");
    }
    // Resolved after the permission check: a refused viewer costs no lookup.
    let filter = match filter_params.to_filter(&state).await {
        Ok(filter) => filter,
        Err(e) => {
            tracing::error!(error = %e, "search type filter could not be resolved");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Html("Search error".to_string()),
            )
                .into_response();
        }
    };
    let stage_ids = read_stages(&state, &viewer, session_stage(&session).await).await;
    // The one statement of what this viewer may be shown (B248): the count
    // and the page below are both built from it, so they agree by
    // construction.
    let visibility = state.items().search_visibility(&viewer, &stage_ids).await;

    // Execute search
    let mut results = match state
        .search()
        .search_filtered(&query, &visibility, &filter, limit, offset)
        .await
    {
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
    let result_views: Vec<SearchResultView> = results
        .results
        .into_iter()
        .map(|r| {
            let url = urls
                .get(&r.id.to_string())
                .cloned()
                .unwrap_or_else(|| format!("/item/{}", r.id));
            SearchResultView {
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
    // Editing the query keeps the filter, the sort and the page size.
    let form = {
        let mut form = form;
        if !filter.types.is_empty() {
            form = form.element(
                "type",
                crate::form::FormElement::hidden()
                    .default_value(filter.types.join(","))
                    .weight(2),
            );
        }
        if filter.sort != crate::search::SearchSort::Relevance {
            form = form.element(
                "sort",
                crate::form::FormElement::hidden()
                    .default_value(filter.sort.as_str())
                    .weight(3),
            );
        }
        if params.limit != default_limit() {
            form = form.element(
                "limit",
                crate::form::FormElement::hidden()
                    .default_value(limit.to_string())
                    .weight(4),
            );
        }
        form
    };
    let search_form = match super::admin_form::render_as(&state, &session, &viewer, form, &[]).await
    {
        Ok(html) => html,
        Err(refusal) => return refusal,
    };

    // The filter controls (B257): the types this viewer may find, each
    // checked when the request asked for it, and the sorts. Both are plain
    // data for the template's GET form, which works without JavaScript.
    let offered = match state.search().filterable_types(&query, &visibility).await {
        Ok(types) => types,
        Err(e) => {
            tracing::warn!(error = %e, "search type filter could not be listed");
            Vec::new()
        }
    };
    let type_options: Vec<TypeOption> = offered
        .into_iter()
        .map(|name| TypeOption {
            label: state
                .content_types()
                .get(&name)
                .map(|t| t.label)
                .filter(|l| !l.trim().is_empty())
                .unwrap_or_else(|| name.clone()),
            checked: filter.types.contains(&name),
            name,
        })
        .collect();
    let sort_options: Vec<SortOption> = crate::search::SearchSort::ALL
        .iter()
        .map(|s| SortOption {
            value: s.as_str(),
            label: s.label(),
            selected: *s == filter.sort,
        })
        .collect();
    // The query string every pager link keeps: every pair of the request
    // as it was sent, except `page`.
    let pager_query = {
        let mut pager = url::form_urlencoded::Serializer::new(String::new());
        let mut has_q = false;
        for (key, value) in url::form_urlencoded::parse(raw.as_deref().unwrap_or("").as_bytes()) {
            if key == "page" {
                continue;
            }
            has_q |= key == "q";
            pager.append_pair(&key, &value);
        }
        if !has_q {
            pager.append_pair("q", &query);
        }
        pager.finish()
    };
    let limit_param = (params.limit != default_limit()).then_some(limit);
    // Build template context
    let mut context = Context::new();
    context.insert("search_form", &search_form);
    context.insert("query", &query);
    context.insert("type_options", &type_options);
    context.insert("sort_options", &sort_options);
    context.insert("pager_query", &pager_query);
    context.insert("limit_param", &limit_param);
    context.insert(
        "filters_active",
        &(!filter.types.is_empty() || filter.sort != crate::search::SearchSort::Relevance),
    );
    // Each snippet is already HTML, escaped exactly once by
    // `crate::search::snippet::render`; the template prints it `| safe`.
    context.insert("results", &result_views);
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
    context.insert("next_page", &(page + 1));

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
    context.insert("scolta_config", &settings.scolta_config(&site_name));

    // Render template
    match state.theme().tera().render("search.html", &context) {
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
    RawQuery(raw): RawQuery,
) -> Response {
    let window = paging.window(SEARCH_PER_PAGE, SEARCH_MAX_PER_PAGE);
    let filter_params = FilterParams::parse(raw.as_deref());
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
    // Resolved after the permission check: a refused viewer costs no lookup.
    let filter = match filter_params.to_filter(&state).await {
        Ok(filter) => filter,
        Err(e) => {
            tracing::error!(error = %e, "search type filter could not be resolved");
            return crate::error::AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Search failed",
            )
            .into_response();
        }
    };
    let stage_ids = read_stages(&state, &viewer, session_stage(&session).await).await;
    // The one statement of what this viewer may be shown (B248): the count
    // and the page below are both built from it, so they agree by
    // construction.
    let visibility = state.items().search_visibility(&viewer, &stage_ids).await;

    // Execute search
    let mut results = match state
        .search()
        .search_filtered(&query, &visibility, &filter, window.per_page, window.offset)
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
