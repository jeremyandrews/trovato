//! The front page.
//!
//! `/` is whatever the configured front page path renders. [`with_front_page`]
//! wraps the whole application: a request for `/` (or `/{lang}`, the front page
//! read in another language) has its URI replaced with the configured path
//! before routing, and goes through the same router, middleware and handlers as
//! a request for that path would. An item, a gather listing, a plugin route, an
//! alias of any of these, and any route type added later are all served the
//! same way, with their own access checks, cache headers and query string
//! handling. This is Drupal's `system.site:page.front`: an inbound path
//! rewrite, not a renderer per route type.
//!
//! With nothing configured, an invalid path, or a path the site answers 404
//! for, `/` is the stock front page: the promoted items listing.
//!
//! Per site (BG52a): on a site's own host the path is the site's own
//! `site_front_page`, and with none, `/` is the stock front page, the site's
//! own promoted items, never the network's front page. The network host, a
//! single site and `header` mode read the network's value.

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::Duration;

use crate::routes::routing::get;
use axum::{
    Extension, Router,
    body::Body,
    extract::{Request, State},
    http::{Method, StatusCode, Uri},
    response::{Html, IntoResponse, Response},
};
use serde::Deserialize;
use tower::ServiceExt;
use tower_sessions::Session;

use uuid::Uuid;

use crate::menu::docs::CardLink;
use crate::middleware::language::{ResolvedLanguage, text_direction_for_language};
use crate::models::stage::LIVE_STAGE_ID;
use crate::models::{SiteConfig, UrlAlias};
use crate::state::AppState;
use crate::tap::UserContext;
use crate::theme::settings::{Sidebar, Signature};

/// How long a server trusts its cached front page path without a cache
/// generation bump: the bound on staleness when Redis cannot be reached, or
/// when the value was written straight into `site_config`.
const FRONT_PAGE_TTL: Duration = Duration::from_secs(60);

/// The most front page paths held at once, one per site (and one for the
/// network): the per site capacity the content type registry's cache of
/// sites' own types uses.
const MAX_SITE_CAPACITY: u64 = 100_000;

/// Create the front page router: the stock front page at `/`.
pub fn router() -> Router<AppState> {
    Router::new().route("/", get(front_page))
}

/// The stock front page: the promoted items listing.
///
/// Reached when no front page is configured, or the configured one cannot be
/// served. A configured front page never reaches this handler; see
/// [`with_front_page`].
async fn front_page(
    State(state): State<AppState>,
    Extension(lang): Extension<ResolvedLanguage>,
    requested: Option<Extension<crate::middleware::RequestedPath>>,
    session: Session,
) -> Response {
    render_front_page(&state, &session, lang.0, requested.map(|Extension(r)| r.0)).await
}

/// The stock front page of the request's site: also what the theme preview
/// draws (`routes::theme_sheet`).
pub(crate) async fn render_front_page(
    state: &AppState,
    session: &Session,
    active_language: String,
    requested_path: Option<String>,
) -> Response {
    let viewer = super::item::get_user_context(session, state).await;
    let (listing, lead_photo, aside) =
        render_promoted_listing(state, &viewer, &active_language).await;
    let content = listing.html;

    let mut context = tera::Context::new();
    super::helpers::merge_page_assets(
        state.theme(),
        &mut context,
        &listing.stylesheets,
        &listing.scripts,
        state.runtime().map_tiles.as_ref(),
    );
    // The newest post, for a theme that draws a signature from it.
    if let Some(latest) = &listing.latest {
        context.insert("latest", latest);
    }
    if let Some(photo) = lead_photo {
        context.insert("front_hero", &photo);
    }
    insert_language_context(&mut context, &active_language);
    if let Some(ref requested_path) = requested_path {
        context.insert("requested_path", requested_path);
    }
    // The listing goes in with the context, so a section menu tile can list
    // its headings (a grouped listing's group labels); it is read, and given
    // ids, only if one does.
    let sections = crate::content::headings::PageSections::new(content);
    super::helpers::inject_site_context_with_sections(
        state,
        session,
        &viewer,
        &mut context,
        "/",
        Some(&sections),
        None,
    )
    .await;
    let (content, headings) = sections.into_parts();
    if let Some(aside) = aside {
        prepend_to_region(&mut context, "sidebar", &aside);
    }
    if state.theme().current_signature() == Some(Signature::Project)
        && let Some(docs) = context.get("menus_by_name").and_then(|m| m.get("docs"))
        && let Ok(links) = Vec::<CardLink<'_>>::deserialize(docs)
    {
        let cards = crate::menu::docs::cards(state, &viewer, &active_language, &links).await;
        context.insert("docs_cards", &cards);
    }

    match state.theme().render_page(
        "/front",
        &crate::i18n::text("Home", &[]),
        &content,
        &mut context,
    ) {
        Ok(html) => match &headings {
            Some(headings) => {
                Html(crate::content::headings::settle(html, headings)).into_response()
            }
            None => Html(html).into_response(),
        },
        Err(e) => {
            tracing::error!(error = %e, "failed to render the front page");
            super::helpers::render_server_error("The front page could not be displayed.")
        }
    }
}

tokio::task_local! {
    /// Set while a request for `/` is being served by the configured path.
    static FRONT_PAGE: ();
}

/// Whether the request being handled is the front page served through its
/// configured path.
///
/// A handler reached this way answers for `/`, not for its own address, which
/// matters to anything that names the page's address: the canonical link, and
/// the language alternates. Request extensions do not reach the shared render
/// helpers, so this is a task-local, set around the dispatch in
/// [`with_front_page`].
pub fn is_front_page_request() -> bool {
    FRONT_PAGE.try_with(|_| ()).is_ok()
}

/// Run `page`, which draws the page configured as the front page, as the front
/// page: what a live block's failed form does when it was sent from `/`
/// ([`super::live_blocks`]).
pub(super) async fn as_front_page<T>(page: impl std::future::Future<Output = T>) -> T {
    FRONT_PAGE.scope((), page).await
}

/// The front page paths, cached per site, and the application they are
/// dispatched through.
///
/// A path is read from `site_config` once per site (`None`: the network's
/// own) and kept until a write bumps the `SiteConfig` cache generation (any
/// server's write clears every server's copies) or `FRONT_PAGE_TTL` (a
/// minute) passes, so `/` costs no database query to find out what it is.
/// Bounded by `MAX_SITE_CAPACITY` entries.
pub struct FrontPageConfig {
    cached: moka::sync::Cache<Option<Uuid>, Option<String>>,
    /// Raised by every [`Self::clear`]. A read that started before a clear
    /// stores nothing, so a value read before a write can never be cached
    /// after the write's clear.
    cleared: std::sync::atomic::AtomicU64,
    /// The `(site, path)` pairs a warning was logged for, so a broken front
    /// page logs once per site rather than on every request for `/`.
    warned: moka::sync::Cache<(Option<Uuid>, String), ()>,
    /// The application [`with_front_page`] wraps, for checking a path before
    /// it is saved. Weak: the application holds the state that holds this.
    app: parking_lot::RwLock<Weak<Router>>,
}

impl Default for FrontPageConfig {
    fn default() -> Self {
        Self {
            cached: moka::sync::Cache::builder()
                .max_capacity(MAX_SITE_CAPACITY)
                .time_to_live(FRONT_PAGE_TTL)
                .build(),
            cleared: std::sync::atomic::AtomicU64::new(0),
            warned: moka::sync::Cache::builder()
                .max_capacity(MAX_SITE_CAPACITY)
                .build(),
            app: parking_lot::RwLock::default(),
        }
    }
}

impl FrontPageConfig {
    /// The configured front page path of `site` (`None`: the network's), if
    /// any, from the cache. A site's is its own row only: with none, the
    /// site's `/` is the stock front page, never the network's front page.
    pub async fn path(&self, pool: &sqlx::PgPool, site: Option<Uuid>) -> Option<String> {
        if let Some(path) = self.cached.get(&site) {
            return path;
        }

        let epoch = self.epoch();
        let read = match site {
            Some(site) => SiteConfig::get_own_for_tenant(pool, "site_front_page", site)
                .await
                .map(|value| {
                    value
                        .and_then(|v| v.as_str().map(String::from))
                        .filter(|s| !s.is_empty())
                }),
            None => SiteConfig::front_page(pool).await,
        };
        match read {
            Ok(path) => {
                self.store(site, path.clone(), epoch);
                path
            }
            Err(e) => {
                // Not cached: a database that cannot be read now may be
                // readable on the next request.
                tracing::warn!(error = %e, "failed to read the front page setting");
                None
            }
        }
    }

    /// The clear count a read starts under, for [`Self::store`].
    fn epoch(&self) -> u64 {
        self.cleared.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Cache `path` for `site`, read under `epoch`, unless a clear has run
    /// since: then the read may predate the write the clear was for.
    fn store(&self, site: Option<Uuid>, path: Option<String>, epoch: u64) {
        if self.epoch() == epoch {
            self.cached.insert(site, path);
            // A clear that ran between the check and the insert removes
            // what it may have missed.
            if self.epoch() != epoch {
                self.cached.invalidate(&site);
            }
        }
    }

    /// Forget every cached path, so the next request reads it again.
    pub fn clear(&self) {
        self.cleared
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.cached.invalidate_all();
        self.warned.invalidate_all();
    }

    /// Log `message` for `site`'s `path`, once per site and path. Returns
    /// whether it logged.
    fn warn_once(&self, site: Option<Uuid>, path: &str, message: &str) -> bool {
        let key = (site, path.to_string());
        if self.warned.contains_key(&key) {
            return false;
        }
        self.warned.insert(key, ());
        tracing::warn!(front_page = %path, "{message}; serving the default front page");
        true
    }

    /// The status an anonymous `GET` of `path` on `site` (`None`: the network
    /// or a single site) answers with, through the whole application, or
    /// `None` when there is no application to ask (a state built without
    /// [`with_front_page`]).
    ///
    /// In `host` mode the request names that site's own host, since a path
    /// exists on one site and not another and a request with no `Host` is an
    /// unknown host's. A site with no address has no path either.
    ///
    /// What the admin form uses to tell whether a path resolves: the router is
    /// the only thing that knows every route, so it is asked rather than
    /// second-guessed with a list of route types.
    pub(crate) async fn probe(
        &self,
        state: &AppState,
        site: Option<Uuid>,
        path: &str,
    ) -> Option<StatusCode> {
        let app = self.app.read().upgrade()?;
        let mut request = Request::get(path).header(axum::http::header::ACCEPT, "text/html");
        let runtime = state.runtime();
        if runtime.tenant_resolution == crate::middleware::TenantResolution::Host {
            let host = match site {
                Some(site) => match state.tenant_domains().address_of(site) {
                    Some(address) => Some(address.to_string()),
                    None => return Some(StatusCode::NOT_FOUND),
                },
                None => runtime.network_host.clone(),
            };
            if let Some(host) = host {
                request = request.header(axum::http::header::HOST, host);
            }
        }
        let mut request = request.body(Body::empty()).ok()?;
        request
            .extensions_mut()
            .insert(axum::extract::ConnectInfo(std::net::SocketAddr::from((
                [127, 0, 0, 1],
                0,
            ))));
        // On a task of its own, so the nested application runs on a fresh stack
        // rather than on top of the admin request that asked.
        let router = app.as_ref().clone();
        tokio::spawn(async move {
            let response = router.oneshot(request).await;
            response.unwrap_or_else(|err| match err {}).status()
        })
        .await
        .ok()
    }
}

/// Serve `/` as the configured front page path.
///
/// Wraps the finished application (every layer included), so the rewrite
/// happens before routing: axum matches a route before any `Router::layer`
/// middleware runs, so a rewrite inside the application could not change which
/// handler answers. The request is otherwise untouched — method, headers,
/// cookies and query string — and the response is the path's own, status and
/// cache headers included.
///
/// A path the site answers 404 for at `/` (a deleted item, a removed gather)
/// falls back to the stock front page, with one warning in the log.
pub fn with_front_page(state: AppState, app: Router) -> Router {
    let app = Arc::new(app);
    *state.front_page().app.write() = Arc::downgrade(&app);
    Router::new().fallback(move |request: Request| {
        let state = state.clone();
        let app = app.clone();
        async move { dispatch(&state, &app, request).await }
    })
}

async fn forward(app: &Router, request: Request) -> Response {
    app.clone()
        .oneshot(request)
        .await
        .unwrap_or_else(|err| match err {})
}

async fn dispatch(state: &AppState, app: &Router, request: Request) -> Response {
    let Some(prefix) = front_page_prefix(state, request.uri().path()) else {
        return forward(app, request).await;
    };
    let config = state.front_page();
    // The site the host names, as `resolve_tenant` will resolve it: this
    // wrapper runs before that layer, so it cannot read the request's scope.
    let site = crate::middleware::tenant::site_of_host(state, &request);
    let Some(configured) = config.path(state.db(), site).await else {
        return forward(app, request).await;
    };
    let Some(target) = local_front_path(&configured) else {
        config.warn_once(site, &configured, "front page is not a local path");
        return forward(app, request).await;
    };
    let Some(uri) = front_page_uri(&prefix, target, request.uri().query()) else {
        config.warn_once(site, &configured, "front page is not a valid path");
        return forward(app, request).await;
    };

    // A body cannot be replayed, so only a request without one can fall back
    // to the stock page after the target has answered.
    let retry = matches!(*request.method(), Method::GET | Method::HEAD).then(|| {
        let mut stock = Request::new(Body::empty());
        *stock.method_mut() = request.method().clone();
        *stock.uri_mut() = request.uri().clone();
        *stock.version_mut() = request.version();
        *stock.headers_mut() = request.headers().clone();
        *stock.extensions_mut() = request.extensions().clone();
        stock
    });

    let (mut parts, body) = request.into_parts();
    // The address as asked for, so the menu marks "Home" active: language
    // negotiation records it only when nothing has yet.
    parts.extensions.insert(crate::middleware::RequestedPath(
        parts.uri.path().to_string(),
    ));
    parts
        .extensions
        .insert(crate::middleware::RequestedPathAndQuery(
            parts
                .uri
                .path_and_query()
                .map_or_else(|| "/".to_string(), |p| p.as_str().to_string()),
        ));
    parts.uri = uri;

    let response = FRONT_PAGE
        .scope((), forward(app, Request::from_parts(parts, body)))
        .await;

    match retry {
        Some(stock) if response.status() == StatusCode::NOT_FOUND => {
            config.warn_once(site, target, "front page answered 404 Not Found");
            forward(app, stock).await
        }
        _ => response,
    }
}

/// The language prefix of a request for the front page: `""` for `/`, and
/// `/{lang}` for `/{lang}` or `/{lang}/` in a known language (the default
/// included: language negotiation serves or redirects it, B161).
/// `None` for any other path.
fn front_page_prefix(state: &AppState, path: &str) -> Option<String> {
    if path == "/" {
        return Some(String::new());
    }
    let language = path.strip_prefix('/')?;
    let language = language.strip_suffix('/').unwrap_or(language);
    state
        .known_languages()
        .iter()
        .any(|l| l == language)
        .then(|| format!("/{language}"))
}

/// The URI `/` is served as: the language prefix, the configured path, and the
/// query string of the request joined onto any the path carries.
fn front_page_uri(prefix: &str, target: &str, query: Option<&str>) -> Option<Uri> {
    let mut uri = format!("{prefix}{target}");
    if let Some(query) = query.filter(|q| !q.is_empty()) {
        // The configured path may carry a query of its own — a gather with a
        // preset filter, say — so join rather than assume.
        uri.push(if target.contains('?') { '&' } else { '?' });
        uri.push_str(query);
    }
    uri.parse().ok()
}

/// Whether a path is a local absolute path this site can serve.
///
/// Local means absolute, with no scheme and no host, so that a site's front
/// page can never be aimed at another origin. Shared with the admin form so
/// that what is saved and what is served agree on what a path is.
pub(crate) fn is_local_path(path: &str) -> bool {
    // Absolute local path only. This rejects "https://example.com/" and
    // "example.com/path" outright, and "//example.com" is protocol-relative:
    // a browser reads it as another host.
    if !path.starts_with('/') || path.starts_with("//") {
        return false;
    }

    // Browsers fold a backslash into a slash when parsing a URL, so "/\evil"
    // is protocol-relative by another spelling.
    if path.contains('\\') {
        return false;
    }

    // Whitespace and control characters have no place in a path, and a browser
    // may strip them before parsing what is left.
    !path
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '"' || c == '<' || c == '>')
}

/// Validate a configured front page path and return it for serving.
///
/// `/` is rejected along with anything non-local: it is the front page itself,
/// not a path it can be served as.
pub(crate) fn local_front_path(configured: &str) -> Option<&str> {
    let path = configured.trim();

    if !is_local_path(path) || path == "/" {
        return None;
    }

    Some(path)
}

/// Record the language this response was negotiated in.
///
/// Set before `inject_site_context`, which only supplies the site default when
/// the context does not already carry a language. The route knows the answer;
/// the helper only has a fallback.
fn insert_language_context(context: &mut tera::Context, active_language: &str) {
    context.insert("active_language", active_language);
    context.insert(
        "text_direction",
        text_direction_for_language(active_language),
    );
}

/// Render promoted items listing HTML.
///
/// Asks for promoted items directly, with paging, rather than filtering a page
/// of published items: promotion is what decides membership of this list, so
/// it has to decide the query too.
///
/// The list is the viewer's: every item goes through the item access path
/// ([`crate::content::ItemService::filter_page_for_view`]), so a viewer
/// without `access content`, or one a plugin denies an item to, is not shown
/// it, and a field they may not view is not used for its teaser.
///
/// Each item is drawn through a lens, as the theme's `post_list` asks
/// (`summary` by default; [`crate::display::post_list`]), with the same
/// batched loads as every other listing.
///
/// With a `photo` header style the front page opens with its lead item's
/// photo (docs/design/themes.md, "Locanda"): the lead leaves the list, and
/// its image is resolved in the list's own file lookup and returned; a lead
/// whose file is not an image the viewer may be served stays in the list.
///
/// A theme with the `lead` signature draws the first items above the list,
/// and with its sidebar on, also gets each author's latest item from the
/// same rows, for the sidebar; one with `most_discussed`, with its sidebar
/// on, the week's most discussed items of those rows.
async fn render_promoted_listing(
    state: &AppState,
    viewer: &UserContext,
    language: &str,
) -> (
    crate::display::post_list::Drawn,
    Option<serde_json::Value>,
    Option<String>,
) {
    // A listing of items, same as a gather query's (B303): promoting,
    // demoting or editing any item should purge this page from a CDN, so it
    // carries the `items` tag rather than one `item:<uuid>` tag per row
    // (`list_promoted` is a raw query, not `ItemService::load`, so nothing
    // else records it).
    crate::edge_cache::tags::record_items();
    let limit = state.theme().current_front_page_listing();

    // Over-fetch so a few items the viewer may not see do not leave the
    // listing short.
    let candidates = state
        .items()
        .list_promoted(limit * 3, 0)
        .await
        .unwrap_or_default();
    // Each candidate's stored count of published comments, loaded with it:
    // a row template reads it as `item.comment_count` (Pietra's "Comments
    // (n)" link), and a `most_discussed` theme's aside and dense rows show
    // it. A comment purges its item's tag, so a cached page follows it.
    let signature = state.theme().current_signature();
    let comments: HashMap<Uuid, i64> = candidates
        .iter()
        .map(|p| (p.item.id, p.comment_count))
        .collect();
    let candidates = candidates.into_iter().map(|p| p.item).collect();
    let mut promoted = state
        .items()
        .filter_page_for_view(candidates, viewer, "view", limit as usize)
        .await;

    let lead = state
        .theme()
        .current_lead_photo()
        .then(|| lead_photo(&promoted))
        .flatten();
    if promoted.is_empty() {
        return (crate::display::post_list::Drawn::default(), None, None);
    }
    let sidebar = state.theme().current_settings().sidebar;
    let stories = Stories {
        signature,
        // "Latest from each author": each author's newest item, newest
        // first. By `created`, not list order: the list puts sticky items
        // first.
        latest: (signature == Some(Signature::Lead) && sidebar == Some(Sidebar::Right))
            .then(|| latest_of_each_author(&promoted)),
        discussed: signature == Some(Signature::MostDiscussed)
            && sidebar.is_some_and(|s| s != Sidebar::None),
        comments,
    };
    let Some(lead) = lead else {
        let (drawn, aside) = draw_promoted(state, viewer, promoted, language, &[], &stories).await;
        return (drawn, None, aside);
    };

    // The lead leaves the list, and its file rides the list's own lookup.
    // Should that file prove not to be an image the viewer may be served,
    // the list is drawn again with the lead in it, so no item goes missing;
    // that case alone costs the second lookup.
    let all = promoted.clone();
    promoted.remove(0);
    let (mut drawn, aside) =
        draw_promoted(state, viewer, promoted, language, &[lead], &stories).await;
    let photo = drawn.files.remove(&lead).filter(|file| {
        file["mime"]
            .as_str()
            .is_some_and(|m| m.starts_with("image/"))
    });
    if photo.is_none() {
        let (drawn, aside) = draw_promoted(state, viewer, all, language, &[], &stories).await;
        return (drawn, None, aside);
    }
    (drawn, photo, aside)
}

/// What a theme's signature asks of the front page's list.
struct Stories {
    /// The theme's signature.
    signature: Option<Signature>,
    /// The items "Latest from each author" names, in order, when the
    /// sidebar is on.
    latest: Option<Vec<Uuid>>,
    /// "Most discussed this week" opens the sidebar.
    discussed: bool,
    /// Each item's stored comment count.
    comments: HashMap<Uuid, i64>,
}

/// Each author's newest item of `items`, newest first.
fn latest_of_each_author(items: &[crate::models::Item]) -> Vec<Uuid> {
    let mut newest: std::collections::HashMap<Uuid, (i64, Uuid)> = std::collections::HashMap::new();
    for item in items {
        let entry = newest
            .entry(item.author_id)
            .or_insert((item.created, item.id));
        if (item.created, item.id) > *entry {
            *entry = (item.created, item.id);
        }
    }
    let mut latest: Vec<(i64, Uuid)> = newest.into_values().collect();
    latest.sort_unstable_by(|a, b| b.cmp(a));
    latest.into_iter().map(|(_, id)| id).collect()
}

/// The promoted `items` drawn as the front page's list, with the files of
/// `also` resolved in the same lookup and returned in `files`; the HTML is
/// empty when there are no items. With `stories.latest` or
/// `stories.discussed`, also the sidebar's list, from the same rows.
async fn draw_promoted(
    state: &AppState,
    viewer: &UserContext,
    items: Vec<crate::models::Item>,
    language: &str,
    also: &[Uuid],
    stories: &Stories,
) -> (crate::display::post_list::Drawn, Option<String>) {
    // Each item's address: its alias when it has one, `/item/{id}`
    // otherwise, one query for the whole listing (never one per item), the
    // same resolver a gather row and a search result use. Its author's
    // byline likewise, one lookup for every author.
    let ids: Vec<String> = items.iter().map(|item| item.id.to_string()).collect();
    let urls = UrlAlias::canonical_urls_for_ids(state.db(), &ids, &[LIVE_STAGE_ID], language).await;
    let author_ids: Vec<Uuid> = items.iter().map(|item| item.author_id).collect();
    let authors = state.users().author_views(&author_ids, viewer).await;

    let rows: Vec<crate::display::listing::Row> = items
        .into_iter()
        .map(|item| crate::display::listing::Row {
            id: Some(item.id),
            meta: crate::display::plan::ItemMeta {
                url: urls.get(&item.id.to_string()).cloned(),
                created: Some(item.created),
                changed: Some(item.changed),
                author: authors
                    .get(&item.author_id)
                    .map(|a| crate::display::plan::Author {
                        name: a.name.clone(),
                        url: a.url.clone(),
                    }),
                type_label: None,
                excerpt: None,
                comment: false,
            },
            item_type: item.item_type,
            title: item.title,
            fields: item.fields,
            files: std::collections::HashMap::new(),
            media_read: false,
            comments: stories.comments.get(&item.id).copied(),
            comment_mode: item.comment_mode,
        })
        .collect();
    let aside = match &stories.latest {
        Some(latest) => Some(latest_by_author(&rows, latest)),
        None => stories
            .discussed
            .then(|| most_discussed(&rows, chrono::Utc::now().timestamp()))
            .flatten(),
    };
    let has_rows = !rows.is_empty();
    let mut drawn = crate::display::post_list::render(
        state,
        viewer,
        rows,
        language,
        &[LIVE_STAGE_ID],
        also,
        stories.signature,
    )
    .await;
    drawn.html = if has_rows {
        format!("<div class=\"front-listing\">{}</div>", drawn.html)
    } else {
        String::new()
    };
    (drawn, aside)
}

/// A row's address: its alias, else `/item/<id>`.
fn href(row: &crate::display::listing::Row) -> Option<String> {
    row.meta
        .url
        .clone()
        .or_else(|| Some(format!("/item/{}", row.id?)))
}

/// "Latest from each author": the rows `latest` names, in its order,
/// linked, each under its author's name.
fn latest_by_author(rows: &[crate::display::listing::Row], latest: &[Uuid]) -> String {
    let items: String = latest
        .iter()
        .filter_map(|id| rows.iter().find(|row| row.id == Some(*id)))
        .filter_map(|row| {
            let author = row.meta.author.as_ref()?;
            let href = href(row)?;
            Some(format!(
                "<li><span class=\"author-latest__name\">{}</span> <a href=\"{}\">{}</a></li>",
                crate::i18n::data_html(&author.name),
                tera::escape_html(&href),
                crate::i18n::data_html(&row.title)
            ))
        })
        .collect();
    format!(
        "<section class=\"author-latest\" aria-labelledby=\"author-latest\">\
         <h2 id=\"author-latest\">{}</h2><ul>{items}</ul></section>",
        crate::i18n::html("Latest from each author", &[])
    )
}

/// The most comments a post has among `rows` written in the seven days
/// before `now`, most first, newest first among equals: at most five, none
/// without comments, linked with their count. `None` when there is none.
fn most_discussed(rows: &[crate::display::listing::Row], now: i64) -> Option<String> {
    const WEEK: i64 = 7 * 24 * 3600;
    let mut discussed: Vec<(i64, i64, &crate::display::listing::Row)> = rows
        .iter()
        .filter_map(|row| {
            let created = row.meta.created.filter(|c| *c > now - WEEK)?;
            Some((row.comments.filter(|n| *n > 0)?, created, row))
        })
        .collect();
    discussed.sort_by_key(|&(count, created, _)| std::cmp::Reverse((count, created)));
    let items: String = discussed
        .iter()
        .take(5)
        .filter_map(|(count, _, row)| {
            let href = href(row)?;
            Some(format!(
                "<li><a href=\"{}\">{}</a> <span class=\"most-discussed__count\">{}</span></li>",
                tera::escape_html(&href),
                crate::i18n::data_html(&row.title),
                crate::i18n::html_count("{count} comment", "{count} comments", *count)
            ))
        })
        .collect();
    (!items.is_empty()).then(|| {
        format!(
            "<section class=\"most-discussed\" aria-labelledby=\"most-discussed\">\
             <h2 id=\"most-discussed\">{}</h2><ol>{items}</ol></section>",
            crate::i18n::html("Most discussed this week", &[])
        )
    })
}

/// `html` drawn first in the page's region `name`, before its tiles.
fn prepend_to_region(context: &mut tera::Context, name: &str, html: &str) {
    let mut regions = context
        .get("regions")
        .and_then(|r| r.as_object().cloned())
        .unwrap_or_default();
    let tiles = regions
        .get(name)
        .and_then(|t| t.as_str())
        .unwrap_or_default();
    regions.insert(name.to_string(), format!("{html}{tiles}").into());
    context.insert("regions", &regions);
}

/// The image of the front page's lead item, the first promoted item when it
/// is sticky and its `field_image` names a file.
fn lead_photo(promoted: &[crate::models::Item]) -> Option<Uuid> {
    let first = promoted.first().filter(|item| item.sticky != 0)?;
    crate::content::file_refs::file_field_values(first.fields.get("field_image"))
        .into_iter()
        .next()
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn any_internal_path_is_a_valid_front_page() {
        // Nothing here is a route type the front page knows about — that is
        // the point. A gather alias, a plugin route and an aliased path are
        // all just paths.
        for path in [
            "/devices/online",
            "/blog",
            "/item/0192f0c0-0000-7000-8000-000000000000",
            "/topics/rust",
            "/a/deeply/nested/path",
            "/gather/devices?status=online",
            "/percent%20encoded",
        ] {
            assert_eq!(local_front_path(path), Some(path), "rejected {path}");
        }
    }

    #[test]
    fn surrounding_whitespace_is_trimmed() {
        assert_eq!(local_front_path("  /blog\n"), Some("/blog"));
    }

    #[test]
    fn external_and_malformed_paths_are_rejected() {
        for path in [
            "https://example.com/",
            "http://example.com/blog",
            "//example.com/blog",
            "example.com/blog",
            "blog",
            "/\\example.com",
            "/blog\\..",
            "/blog with space",
            "/blog\r\nLocation: https://example.com",
            "",
        ] {
            assert_eq!(local_front_path(path), None, "accepted {path:?}");
        }
    }

    #[test]
    fn the_front_page_itself_is_not_a_front_page_target() {
        assert_eq!(local_front_path("/"), None);
        assert!(is_local_path("/"), "\"/\" is still a local path");
    }

    #[test]
    fn the_query_string_is_carried_to_the_target() {
        let uri = front_page_uri("", "/devices/online", Some("page=2")).unwrap();
        assert_eq!(uri, "/devices/online?page=2");
    }

    #[test]
    fn a_configured_query_string_is_joined_not_overwritten() {
        let uri = front_page_uri("", "/gather/devices?status=online", Some("page=2")).unwrap();
        assert_eq!(uri, "/gather/devices?status=online&page=2");
    }

    #[test]
    fn without_a_query_string_the_target_is_the_bare_path() {
        assert_eq!(
            front_page_uri("", "/devices/online", None).unwrap(),
            "/devices/online"
        );
        assert_eq!(
            front_page_uri("", "/devices/online", Some("")).unwrap(),
            "/devices/online"
        );
    }

    /// A read that started before a clear (and so may hold the value from
    /// before the write the clear was for) is not cached; one after is.
    #[test]
    fn a_read_from_before_a_clear_is_not_cached() {
        let config = FrontPageConfig::default();
        let site = Some(Uuid::now_v7());
        let before = config.epoch();
        config.clear();
        config.store(site, Some("/old".to_string()), before);
        assert_eq!(config.cached.get(&site), None, "the stale read was cached");
        config.store(site, Some("/new".to_string()), config.epoch());
        assert_eq!(config.cached.get(&site), Some(Some("/new".to_string())));
    }

    /// Two sites with broken front pages, asked in turn, each warn once.
    #[test]
    fn a_broken_front_page_warns_once_per_site() {
        let config = FrontPageConfig::default();
        let (one, two) = (Some(Uuid::now_v7()), Some(Uuid::now_v7()));
        let mut warned = Vec::new();
        for _ in 0..3 {
            warned.push(config.warn_once(one, "/gone", "test"));
            warned.push(config.warn_once(two, "/gone", "test"));
        }
        assert_eq!(warned, [true, true, false, false, false, false]);
        config.clear();
        assert!(
            config.warn_once(one, "/gone", "test"),
            "warned again after a clear"
        );
    }

    #[test]
    fn a_language_prefix_is_kept() {
        assert_eq!(
            front_page_uri("/it", "/blog", Some("page=2")).unwrap(),
            "/it/blog?page=2"
        );
    }
}
