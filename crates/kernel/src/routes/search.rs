//! Search route handlers.

use crate::routes::routing::get;
use axum::{
    Json, Router,
    extract::{Query, RawQuery, State},
    http::{HeaderMap, StatusCode, header},
    response::{Html, IntoResponse, Response},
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
use crate::search::SearchTimedOut;
use crate::state::AppState;
use crate::tap::UserContext;

/// Create the search router.
pub fn router() -> Router<AppState> {
    Router::new().route("/search", get(search_html))
}

/// The search JSON API, under `/api/v1` ([`super::api`]).
///
/// `GET /api/v1/search` is the one JSON search.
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
                ),
        )
        .post(
            "/search/log",
            log_browser_search,
            doc("Count a search the browser ran in Pagefind (analytics beacon)"),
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

    /// Whether the request narrows or reorders the search at all.
    pub fn is_filtered(&self) -> bool {
        !self.types.is_empty() || self.sort != crate::search::SearchSort::Relevance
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
    /// `server` asks for the server's results even where the browser search
    /// would serve the page (B284).
    #[serde(default)]
    pub engine: Option<String>,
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

/// The engine that serves one `/search` request (B284).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Engine {
    /// The in browser Pagefind search; the server runs no query.
    Pagefind,
    /// The server's results; the page loads no Pagefind.
    Server,
}

/// Which engine serves this request: [`Engine::Pagefind`] when the viewer may
/// see exactly what the anonymous visitor the static index is built for sees,
/// else [`Engine::Server`].
///
/// The rule: Pagefind when the viewer is not an administrator, reads Live and
/// nothing else, has no right to their own unpublished items, did not ask for
/// `engine=server`, the index is published (`pagefind-entry.json` exists),
/// and the anonymous role holds `access content` and `search content` (the
/// index is empty otherwise). Server mode for everyone else.
///
/// A signed in viewer must also hold exactly the anonymous role's
/// permissions (`same_permissions`): a grant they have that anonymous lacks
/// may open rows or fields the index does not hold, and a grant anonymous has
/// that they lack may withhold a field the index shows. One known
/// imprecision: group membership and plugin access rules are not tested here
/// because they apply to anonymous visitors too, and would end Pagefind mode
/// on any site that has them.
fn choose_engine(
    visibility: &crate::search::SearchVisibility,
    engine_flag: Option<&str>,
    index_published: bool,
    anonymous_may_search: bool,
    same_permissions: bool,
) -> Engine {
    if same_as_anonymous(visibility, engine_flag)
        && index_published
        && anonymous_may_search
        && same_permissions
    {
        Engine::Pagefind
    } else {
        Engine::Server
    }
}

/// The part of [`choose_engine`]'s rule that needs no lookup: the viewer is
/// not an administrator, reads Live and nothing else, has no right to their
/// own unpublished items, and did not ask for `engine=server`. The handler
/// asks this first, so a request that fails it pays for no file or
/// permission check.
fn same_as_anonymous(
    visibility: &crate::search::SearchVisibility,
    engine_flag: Option<&str>,
) -> bool {
    !visibility.admin_bypass
        && visibility.stage_ids == [crate::models::stage::LIVE_STAGE_ID]
        && visibility.own_unpublished_author.is_none()
        && engine_flag != Some("server")
}

/// HTML search page.
///
/// The page's work runs boxed: its future is large, and a front page set to
/// `/search` runs it from inside another handler's poll, on a test thread's
/// small stack.
async fn search_html(
    State(state): State<AppState>,
    session: Session,
    Query(params): Query<SearchQuery>,
    RawQuery(raw): RawQuery,
) -> Response {
    Box::pin(search_page(state, session, params, raw)).await
}

/// The body of [`search_html`].
async fn search_page(
    state: AppState,
    session: Session,
    params: SearchQuery,
    raw: Option<String>,
) -> Response {
    let filter_params = FilterParams::parse(raw.as_deref());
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
    // construction. A query that is too long searches nothing, so it builds
    // no visibility and the page is the server's, with its message.
    let visibility = if too_long {
        None
    } else {
        Some(state.items().search_visibility(&viewer, &stage_ids).await)
    };
    // One engine per request (B284): decided once here, and only that
    // engine's work is done below.
    let forced_server = params.engine.as_deref() == Some("server");
    // A filtered or sorted request is the server's (B257): the in browser index
    // holds no sort and no type filter, so it cannot answer one.
    let engine_flag = if filter_params.is_filtered() {
        Some("server")
    } else {
        params.engine.as_deref()
    };
    let engine = match &visibility {
        Some(visibility)
            if !crate::cron::static_index_off(state.runtime().tenant_resolution)
                && !state.items().field_guard_missing()
                && same_as_anonymous(visibility, engine_flag) =>
        {
            let index_published = tokio::fs::metadata(
                state
                    .runtime()
                    .pagefind_output_dir
                    .join("pagefind-entry.json"),
            )
            .await
            .is_ok_and(|m| m.is_file());
            // Read only when an index is published, so a site with none pays
            // nothing for it.
            let anonymous = if index_published {
                state.permissions().anonymous_permissions().await.ok()
            } else {
                None
            };
            let anonymous_may_search = anonymous
                .as_ref()
                .is_some_and(|p| p.contains(SEARCH_PERMISSION) && p.contains(ACCESS_CONTENT));
            let same_permissions = anonymous.as_ref().is_some_and(|anon| {
                !viewer.authenticated
                    || (viewer.permissions.iter().all(|p| anon.contains(p))
                        && anon.iter().all(|p| viewer.permissions.contains(p)))
            });
            choose_engine(
                visibility,
                engine_flag,
                index_published,
                anonymous_may_search,
                same_permissions,
            )
        }
        _ => Engine::Server,
    };
    if engine == Engine::Pagefind {
        // The browser searches: no query, no result pipeline, no form.
        let mut context = Context::new();
        context.insert("query", &query);
        context.insert("engine", "pagefind");
        context.insert("keep_engine_flag", &false);
        super::helpers::inject_site_context(&state, &session, &mut context, "/search").await;
        let site_name = context
            .get("site_name")
            .and_then(|v| v.as_str())
            .unwrap_or("Trovato")
            .to_string();
        let settings = crate::search::SearchSettings::load(state.db(), state.cache()).await;
        let mut scolta = settings.scolta_config(&site_name);
        // The AI switch (B409b), as the site context just read it: with search
        // AI off the browser asks for no expansion, summary or follow up.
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
        return match state.theme().tera().render("search.html", &context) {
            Ok(html) => Html(html).into_response(),
            Err(e) => {
                tracing::error!(error = ?e, "failed to render search template");
                super::helpers::render_server_error("Search results could not be displayed.")
            }
        };
    }
    // Resolved here, after the engine is chosen: the in browser engine and a
    // refused viewer cost no lookup.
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
    let too_many_words = state.search().has_too_many_words(&query).await;
    let nothing = || crate::search::SearchResults {
        query: String::new(),
        results: Vec::new(),
        total: 0,
        offset,
        limit,
        no_terms: false,
        types: None,
    };
    // Its result rows go through the shared access seam (FR-8 Story 3.7): what drops
    // items the viewer cannot see and redacts restricted-field snippets.
    let searched = match &visibility {
        Some(visibility) if !too_many_words => {
            let search = state.search();
            match search
                .search_offering_types(&query, visibility, &filter, limit, offset)
                .await
            {
                Ok(found) => {
                    state
                        .items()
                        .shown_search_results(search, found, visibility, &filter, &viewer)
                        .await
                }
                Err(e) => Err(e),
            }
        }
        _ => Ok(nothing()),
    };
    let (results, took_too_long) = match searched {
        Ok(r) => (r, false),
        Err(e) if SearchTimedOut::is(&e) => {
            tracing::warn!("a search took too long");
            (nothing(), true)
        }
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
    crate::edge_cache::tags::record_tag(&crate::edge_cache::tags::search_tag(
        crate::tenant_scope::write_tenant(),
    ));
    // The index is one for every site; its rebuild purges this (B644).
    crate::edge_cache::tags::record_tag(crate::edge_cache::tags::SEARCH);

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
                    comment: false,
                },
                files: HashMap::new(),
                media_read: false,
                comments: None,
                comment_mode: None,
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
    let display_sheets = drawn.stylesheets();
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
    // data for the template's GET form, which works without JavaScript. Where nothing was
    // searched, those the request asked for, so that it keeps them.
    let offered = results.types.as_ref().unwrap_or(&filter.types);
    let type_options: Vec<TypeOption> = offered
        .iter()
        .cloned()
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
    context.insert("filters_active", &filter_params.is_filtered());
    context.insert("query_too_long", &too_long);
    context.insert("max_query_length", &crate::search::MAX_QUERY_LENGTH);
    context.insert("too_many_words", &too_many_words);
    context.insert("max_words", &crate::search::MAX_WORDS);
    context.insert("took_too_long", &took_too_long);
    // Each snippet is already HTML, escaped exactly once by
    // `crate::search::snippet::render`; the template prints it `| safe`.
    context.insert("results", &result_views);
    super::helpers::merge_page_assets(
        state.theme(),
        &mut context,
        &display_sheets,
        &display_behaviours,
        state.runtime().map_tiles.as_ref(),
    );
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

    context.insert("engine", "server");
    // The pager keeps the flag when the request had it.
    context.insert("keep_engine_flag", &forced_server);

    // Render template
    match state.theme().tera().render("search.html", &context) {
        Ok(html) if too_long || too_many_words => {
            (StatusCode::BAD_REQUEST, Html(html)).into_response()
        }
        Ok(html) if took_too_long => (StatusCode::SERVICE_UNAVAILABLE, Html(html)).into_response(),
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
    if state.search().has_too_many_words(&query).await {
        return crate::error::AppError::bad_request(crate::search::too_many_words_told())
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

    // Execute search, its result rows through the shared access seam (FR-8
    // Story 3.7).
    let searched = async {
        let found = state
            .search()
            .search_filtered(&query, &visibility, &filter, window.per_page, window.offset)
            .await?;
        state
            .items()
            .shown_search_results(state.search(), found, &visibility, &filter, &viewer)
            .await
    };
    let results = match searched.await {
        Ok(r) => r,
        Err(e) if SearchTimedOut::is(&e) => {
            tracing::warn!("a search took too long");
            return crate::error::AppError::with_status(
                StatusCode::SERVICE_UNAVAILABLE,
                SearchTimedOut::TOLD,
            )
            .into_response();
        }
        Err(e) => {
            tracing::error!(error = %e, "search failed");
            return crate::error::AppError::with_status(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Search failed",
            )
            .into_response();
        }
    };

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

#[cfg(test)]
mod engine_tests {
    use super::*;
    use crate::models::stage::LIVE_STAGE_ID;
    use crate::search::SearchVisibility;
    use uuid::Uuid;

    fn visibility(admin: bool, stages: Vec<Uuid>, own: Option<Uuid>) -> SearchVisibility {
        SearchVisibility {
            admin_bypass: admin,
            stage_ids: stages,
            own_unpublished_author: own,
            group: None,
            site_rule: None,
            plugins: None,
            titles_only: false,
            comments: Default::default(),
        }
    }

    fn choose(v: &SearchVisibility, flag: Option<&str>, index: bool, anon: bool) -> Engine {
        choose_engine(v, flag, index, anon, true)
    }

    #[test]
    fn a_viewer_who_sees_what_anonymous_sees_gets_pagefind() {
        let v = visibility(false, vec![LIVE_STAGE_ID], None);
        assert_eq!(choose(&v, None, true, true), Engine::Pagefind);
    }

    #[test]
    fn each_condition_alone_sends_the_request_to_the_server() {
        let live = visibility(false, vec![LIVE_STAGE_ID], None);
        assert_eq!(choose(&live, Some("server"), true, true), Engine::Server);
        assert_eq!(choose(&live, None, false, true), Engine::Server);
        assert_eq!(choose(&live, None, true, false), Engine::Server);
        let admin = visibility(true, vec![LIVE_STAGE_ID], None);
        assert_eq!(choose(&admin, None, true, true), Engine::Server);
        let author = visibility(false, vec![LIVE_STAGE_ID], Some(Uuid::now_v7()));
        assert_eq!(choose(&author, None, true, true), Engine::Server);
        let staged = visibility(false, vec![Uuid::now_v7(), LIVE_STAGE_ID], None);
        assert_eq!(choose(&staged, None, true, true), Engine::Server);
        let no_stage = visibility(false, vec![], None);
        assert_eq!(choose(&no_stage, None, true, true), Engine::Server);
        // A signed in viewer whose permissions differ from anonymous's.
        assert_eq!(
            choose_engine(&live, None, true, true, false),
            Engine::Server
        );
    }
}
