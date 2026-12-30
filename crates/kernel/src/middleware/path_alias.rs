//! Path alias middleware for URL rewriting.
//!
//! Rewrites incoming requests from alias paths to their source paths,
//! enabling human-readable URLs like /about-us instead of /item/{uuid}.
//!
//! Stage-aware for a holder of `use stages`: the session's active stage is
//! tried first, then Live. Everyone else is looked up on Live only
//! (`routes::helpers::read_stages`).

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use crate::cache::site_share::SiteShareCache;
use axum::{
    body::Body,
    extract::State,
    http::{Request, Uri},
    middleware::Next,
    response::{IntoResponse, Response},
};
use tower_sessions::Session;

use uuid::Uuid;

use crate::middleware::language::ResolvedLanguage;
use crate::models::UrlAlias;
use crate::models::stage::LIVE_STAGE_ID;
use crate::models::url_alias::AliasMatch;
use crate::state::AppState;

/// The stage an alias is looked up on first, before Live: the session's
/// active stage for a holder of `use stages`, else Live
/// ([`crate::routes::helpers::read_stages`]). The viewer is loaded only when the
/// session names a stage, so a request with none costs nothing extra.
async fn alias_stage(state: &AppState, session: &Session) -> Uuid {
    let Some(requested) = crate::routes::helpers::session_stage(session).await else {
        return LIVE_STAGE_ID;
    };
    let viewer = crate::routes::helpers::get_user_context(session, state).await;
    crate::routes::helpers::read_stages(state, &viewer, Some(requested))
        .await
        .first()
        .copied()
        .unwrap_or(LIVE_STAGE_ID)
}

/// Middleware to resolve path aliases to their source paths.
///
/// If the incoming request path matches a URL alias, the request URI
/// is rewritten to the source path (internal rewrite, no redirect).
/// This allows the router to handle the request as if it came to the
/// original source path.
///
/// Stage-aware: reads `active_stage` from the user session. Tries the
/// active stage alias first; if not found, falls back to `"live"`.
/// Anonymous users always resolve against `"live"`.
///
/// System paths are skipped to avoid unnecessary database lookups:
/// - /admin/* - Admin interface
/// - /api/* - API endpoints
/// - /static/* - Static files
/// - /install/* - Installer
/// - /user/* - User authentication
/// - /health - Health check
/// - /item/* - Direct item access (source paths)
pub async fn resolve_path_alias(
    State(state): State<AppState>,
    session: Session,
    mut request: Request<Body>,
    next: Next,
) -> Response {
    let path = request.uri().path();

    // Skip system paths that don't need alias resolution
    if path.starts_with("/admin")
        || path.starts_with("/api")
        || path.starts_with("/static")
        || path.starts_with("/files")
        || path.starts_with("/file")
        || path.starts_with("/install")
        || path.starts_with("/user")
        || path.starts_with("/item")
        || crate::routes::health::is_probe_path(path)
        || path == "/"
    {
        return next.run(request).await;
    }

    // Extract resolved language from request extensions (set by negotiate_language middleware)
    let default_language = state.default_language();
    let language = request
        .extensions()
        .get::<ResolvedLanguage>()
        .map(|l| l.0.as_str())
        .unwrap_or(&default_language);

    let active_stage = alias_stage(&state, &session).await;

    // Look up alias in database with language and stage context.
    // Try the active stage first; fall back to live if not found.
    tracing::debug!(path = %path, language = %language, stage = %active_stage, "looking up path alias");

    let alias_result = lookup_alias(state.db(), path, active_stage, language)
        .await
        .and_then(|found| match decide(found, None) {
            Resolution::Serve(alias) => Some(alias),
            Resolution::Redirect(_) => None,
        });

    if let Some(alias) = alias_result {
        tracing::debug!(
            alias = %alias.alias,
            source = %alias.source,
            stage = %alias.stage_id,
            "found path alias, rewriting"
        );
        if let Ok(new_uri) = rewrite_uri(request.uri(), &alias.source) {
            tracing::debug!(new_uri = %new_uri, "URI rewritten");
            *request.uri_mut() = new_uri;
        }
    } else {
        tracing::debug!(path = %path, "no alias found for path");
    }

    next.run(request).await
}

/// What the alias lookup decided for a requested path.
enum Resolution {
    /// Serve the alias's source at the requested address.
    Serve(UrlAlias),
    /// Send the visitor to this alias (a permanent redirect): the stored
    /// spelling of an alias asked for in another letter case, or the
    /// requested language's own alias of the same page.
    Redirect(String),
}

/// What to do with a match. `prefix_language` is the language the address
/// named by its prefix, if it had one.
///
/// - An exact match in that language, or for a page with no alias of its own
///   in it, is served: every page can be read under every prefix, and links on
///   a page in that language are written that way.
/// - An exact match of another language's alias, for a page that has its own
///   alias in the prefix's language, is redirected there (`/es/recipes/borscht-
///   with-pork-ribs` to `/es/recipes/borscht-con-costillas-de-cerdo`): the old
///   link works and the page keeps one address per language.
/// - A match only ignoring case is redirected to the stored spelling, so
///   `/BLOG/TILLICUM` reaches `/blog/tillicum` and nothing is served twice.
fn decide(found: AliasMatch, prefix_language: Option<&str>) -> Resolution {
    let own = found
        .own_alias
        .filter(|own| prefix_language.is_some() && *own != found.alias.alias);
    if !found.exact {
        return Resolution::Redirect(own.unwrap_or(found.alias.alias));
    }
    match (prefix_language, own) {
        (Some(language), Some(own)) if found.alias.language != language => {
            Resolution::Redirect(own)
        }
        _ => Resolution::Serve(found.alias),
    }
}

/// The forms `path` may be stored in: as requested, and percent-decoded when
/// that differs (and is UTF-8). The decoded form is last, which is the form
/// the case-insensitive match compares.
fn candidates(path: &str) -> Vec<String> {
    let mut forms = vec![path.to_string()];
    if let Ok(decoded) = urlencoding::decode(path)
        && decoded != path
    {
        forms.push(decoded.into_owned());
    }
    forms
}

/// `path` fit for a `Location` header: every byte that is not printable ASCII
/// (an alias with `á` or a space in it) percent-encoded, the rest as stored.
fn location_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_graphic() && byte != b'?' && byte != b'#' {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Look up an alias in one query: on Live, or in the active stage, whose
/// rows come before Live's and which hides the Live rows it removes
/// ([`UrlAlias::resolve_path`]).
async fn lookup_alias(
    pool: &sqlx::PgPool,
    path: &str,
    stage_id: Uuid,
    language: &str,
) -> Option<AliasMatch> {
    let forms = candidates(path);
    let forms: Vec<&str> = forms.iter().map(String::as_str).collect();
    match UrlAlias::resolve_path(pool, &forms, stage_id, language).await {
        Ok(found) => found,
        Err(e) => {
            tracing::warn!(path = %path, stage = %stage_id, error = %e, "error looking up alias");
            None
        }
    }
}

/// How long an answer of [`cached_exact_alias`] is kept without being
/// reread: the bound on staleness for an alias written by a process this one
/// cannot see (an import run as its own process). A write on this server
/// clears the cache at once; another server's write clears it when this
/// server next polls the cache generations ([`clear_exact_alias_cache`]).
const EXACT_ALIAS_TTL: Duration = Duration::from_secs(300);

/// A key of [`EXACT_ALIASES`] within the request's site (the site, `None`
/// outside a `host` scope, is the key's first part, beside this): the path,
/// the session stage, the preferred language and the other language an alias
/// may be in.
type ExactAliasKey = (String, Uuid, String, String);

/// How many answers the exact alias cache keeps, every site's together. Each site
/// of a `host` install, the network host included, holds at most a share of it
/// ([`crate::cache::site_share`], BG66a, BG66c), so one site asking for many
/// distinct paths under a gather route never pushes another site's answers
/// out; a single site may use all of it.
pub const EXACT_ALIAS_CAPACITY: u64 = 10_000;

/// The two candidates stay separate so the viewer's stage access can be
/// checked after a single cache read.
#[derive(Clone, Default)]
struct ExactAliases {
    staged: Option<AliasMatch>,
    live: Option<AliasMatch>,
}

static EXACT_ALIASES: LazyLock<SiteShareCache<ExactAliasKey, ExactAliases>> = LazyLock::new(|| {
    SiteShareCache::installed(
        EXACT_ALIAS_CAPACITY,
        EXACT_ALIAS_TTL,
        crate::services::limit_events::LimitKind::AliasCache,
    )
});

/// How many entries `site` holds in this server's exact alias cache, and the
/// most it may hold now: the fill the network administrator's limit report
/// shows.
pub fn exact_alias_fill(site: uuid::Uuid) -> (u64, u64) {
    (
        EXACT_ALIASES.held(Some(site)),
        EXACT_ALIASES.share_for(Some(site)),
    )
}

/// Moves on every clear of [`EXACT_ALIASES`]. A lookup notes it before
/// reading `url_alias` and drops what it stored if it moved meanwhile, so a
/// read that started before an alias write cannot put the old answer back
/// after the write cleared the cache.
static EXACT_ALIAS_GENERATION: AtomicU64 = AtomicU64::new(0);

/// Drop this server's cache of alias answers for gather route paths: what a
/// `url_alias` write does here at once, and another server's
/// `CacheKind::Menus` bump does on its poll
/// ([`crate::menu::clear_local_config_menus`] calls it).
pub fn clear_exact_alias_cache() {
    EXACT_ALIAS_GENERATION.fetch_add(1, Ordering::AcqRel);
    EXACT_ALIASES.invalidate_all();
}

/// Cache the session stage and Live candidates together, including misses.
async fn cached_exact_alias(
    pool: &sqlx::PgPool,
    path: &str,
    stage_id: Uuid,
    language: &str,
    default_language: &str,
) -> ExactAliases {
    let key = (
        crate::tenant_scope::tenant(),
        (
            path.to_string(),
            stage_id,
            language.to_string(),
            default_language.to_string(),
        ),
    );
    if let Some(cached) = EXACT_ALIASES.get(&key) {
        return cached;
    }
    let generation = EXACT_ALIAS_GENERATION.load(Ordering::Acquire);
    let forms = candidates(path);
    let forms: Vec<&str> = forms.iter().map(String::as_str).collect();
    let languages = [language, default_language];
    let staged = if stage_id == LIVE_STAGE_ID {
        Ok(None)
    } else {
        UrlAlias::resolve_exact_in(pool, &forms, stage_id, language, &languages).await
    };
    // In a stage, Live's candidate is Live as the stage sees it: without the
    // rows the stage removes.
    let live = if stage_id == LIVE_STAGE_ID {
        UrlAlias::resolve_exact_in(pool, &forms, LIVE_STAGE_ID, language, &languages).await
    } else {
        UrlAlias::resolve_exact_live_from(pool, &forms, stage_id, language, &languages).await
    };
    let cacheable = staged.is_ok() && live.is_ok();
    let candidate = |result: anyhow::Result<Option<AliasMatch>>, stage: Uuid| {
        result.unwrap_or_else(|error| {
            tracing::warn!(%path, %stage, %error, "error looking up an exact alias");
            None
        })
    };
    let found = ExactAliases {
        staged: candidate(staged, stage_id),
        live: candidate(live, LIVE_STAGE_ID),
    };
    if cacheable {
        EXACT_ALIASES.insert(key.clone(), found.clone());
        if EXACT_ALIAS_GENERATION.load(Ordering::Acquire) != generation {
            EXACT_ALIASES.invalidate(&key);
        }
    }
    found
}

/// Rewrite a URI to a new path while preserving query string.
fn rewrite_uri(original: &Uri, new_path: &str) -> Result<Uri, axum::http::uri::InvalidUri> {
    // Preserve query string if present
    if let Some(query) = original.query() {
        format!("{new_path}?{query}").parse()
    } else {
        new_path.parse()
    }
}

/// Fallback handler for path alias resolution.
///
/// Called for requests that don't match any registered route. Looks up URL
/// aliases in the database and, if found, forwards the request to the inner
/// router with the rewritten URI (transparent internal rewrite).
///
/// In Axum 0.8, `Router::layer()` middleware runs after route matching, so
/// URI rewriting in middleware cannot affect which route is matched. This
/// fallback receives all unmatched requests and re-dispatches them to the
/// inner router after resolving any URL alias.
pub async fn path_alias_fallback(
    state: AppState,
    session: Session,
    router: std::sync::Arc<axum::Router>,
    mut request: Request<Body>,
) -> Response {
    use tower::ServiceExt;

    let raw_path = request.uri().path().to_string();

    // Redirect trailing-slash URLs to their canonical no-slash form so that
    // `/conferences/` resolves the same alias as `/conferences`.  The root `/`
    // is the only path that is allowed to keep its trailing slash.
    if raw_path.len() > 1 && raw_path.ends_with('/') {
        let canonical = raw_path.trim_end_matches('/');
        let location = if let Some(query) = request.uri().query() {
            format!("{canonical}?{query}")
        } else {
            canonical.to_string()
        };
        return axum::response::Redirect::permanent(&location).into_response();
    }

    // Strip language prefix if present (e.g., /it/conferences → /conferences).
    // The language middleware sets ResolvedLanguage in extensions but can't
    // rewrite the URI for route matching in Axum 0.8 (middleware runs after
    // route matching). The fallback handles this by stripping the prefix
    // before looking up aliases.
    let asked = Asked::of(&state, &request);
    let had_lang_prefix = asked.had_lang_prefix;
    let path = asked.path.clone();
    let language = asked.language.clone();

    // Store the resolved language in extensions so downstream handlers see it,
    // and as the language the request's interface text renders in.
    crate::i18n::set_request_language(&language, &state.languages().prefix(&language));
    request
        .extensions_mut()
        .insert(ResolvedLanguage(language.clone()));

    let active_stage = alias_stage(&state, &session).await;
    let asked_prefix = asked.prefix.clone();
    let prefix_language = asked.prefix_language.as_deref();
    let lookup_language = asked.lookup_language();

    // Look up alias: try active stage, then fall back to live. One query
    // either way: exact (as requested or percent-decoded) or ignoring case.
    if let Some(found) = lookup_alias(state.db(), &path, active_stage, lookup_language).await {
        request = match answer(
            decide(found, prefix_language),
            &asked_prefix,
            &router,
            request,
        )
        .await
        {
            Ok(response) => return response,
            Err(request) => request,
        };
    }

    // An item's task under its alias: `/blog/my-post/edit`, or an imported
    // site's old `/<n>/delete` address kept as an alias of the item. Only a
    // path nothing else answered reaches here, so a page view pays nothing.
    // Only for a viewer who may see the item: to anyone else the address is
    // as missing as the alias itself, and the item's id is not given away.
    if let Some(target) =
        item_task_target(&state, &session, &path, active_stage, lookup_language).await
    {
        let location = match request.uri().query() {
            Some(query) => format!("{asked_prefix}{target}?{query}"),
            None => format!("{asked_prefix}{target}"),
        };
        return axum::response::Redirect::temporary(&location).into_response();
    }

    // No alias found. The stripped path may still name a real route, so forward
    // it to the inner router rather than 404 here: `/it/search` is `/search`
    // read in Italian, not a missing page.
    //
    // Whether a prefix was there cannot be answered from this URI.
    // `negotiate_language` strips one off every request it handles, which is too
    // late to affect route matching (axum 0.8 runs `Router::layer` middleware
    // *after* the route is chosen) but early enough that `strip_language_prefix`
    // above finds nothing left to strip. So `had_lang_prefix` is false for every
    // request that reached here through that middleware, which is all of them,
    // and this branch never ran: every language-prefixed address that was not a
    // content alias 404'd, the front page at `/it/` included.
    //
    // `RequestedPath` is recorded before that strip and is the only surviving
    // record of the address the visitor asked for. Both conditions are kept: the
    // local strip is what a caller that never ran the middleware relies on.
    let stripped_upstream = request
        .extensions()
        .get::<crate::middleware::RequestedPath>()
        .is_some_and(|asked| asked.0 != raw_path);

    if ((had_lang_prefix && path != raw_path) || stripped_upstream)
        && let Ok(new_uri) = rewrite_uri(request.uri(), &path)
    {
        *request.uri_mut() = new_uri;
        return router
            .as_ref()
            .clone()
            .oneshot(request)
            .await
            .unwrap_or_else(|err| match err {});
    }

    // No alias and no language prefix: the one 404 page.
    crate::routes::helpers::render_not_found()
}

/// The address a request asked for, as the alias lookup reads it.
struct Asked {
    /// The path with any language prefix stripped.
    path: String,
    /// The language the request is read in: the prefix's, else what
    /// `negotiate_language` resolved, else the site's default.
    language: String,
    /// Whether the prefix was stripped here, rather than by
    /// `negotiate_language` before the request was routed.
    had_lang_prefix: bool,
    /// The language prefix the address was asked with (`/it`), or empty.
    prefix: String,
    /// The language `prefix` names, if it names a known one.
    prefix_language: Option<String>,
}

impl Asked {
    fn of(state: &AppState, request: &Request<Body>) -> Self {
        let raw_path = request.uri().path();
        let known_languages = state.known_languages();
        let (path, resolved_lang) = strip_language_prefix(raw_path, &known_languages);
        let had_lang_prefix = resolved_lang.is_some();

        // Read resolved language — prefer what we just stripped, fall back to
        // what the middleware set, then default.
        let language = resolved_lang
            .or_else(|| {
                request
                    .extensions()
                    .get::<ResolvedLanguage>()
                    .map(|l| l.0.clone())
            })
            .unwrap_or_else(|| state.default_language());

        // The language prefix the address was asked with, if any: the one
        // stripped here, or the one `negotiate_language` stripped before it
        // (the requested path ends with what is left).
        let prefix: String = if had_lang_prefix {
            raw_path[..raw_path.len() - path.len()].to_string()
        } else {
            request
                .extensions()
                .get::<crate::middleware::RequestedPath>()
                .and_then(|asked| asked.0.strip_suffix(raw_path).map(str::to_string))
                .filter(|prefix| prefix.len() > 1)
                .unwrap_or_default()
        };
        let prefix_language = prefix
            .strip_prefix('/')
            .filter(|l| known_languages.iter().any(|k| k == l))
            .map(str::to_string);
        Self {
            path,
            language,
            had_lang_prefix,
            prefix,
            prefix_language,
        }
    }

    /// The language aliases are looked up in: the prefix's, else the
    /// request's.
    fn lookup_language(&self) -> &str {
        self.prefix_language.as_deref().unwrap_or(&self.language)
    }
}

/// Answer `request` as `resolution` says: a permanent redirect, under the
/// prefix it was asked with, or the alias's source served from `router` at
/// the requested address. The request back when its address cannot be
/// rewritten to the source.
async fn answer(
    resolution: Resolution,
    asked_prefix: &str,
    router: &Arc<axum::Router>,
    mut request: Request<Body>,
) -> Result<Response, Request<Body>> {
    use tower::ServiceExt;

    match resolution {
        Resolution::Redirect(target) => {
            let location = match request.uri().query() {
                Some(query) => format!("{asked_prefix}{}?{query}", location_path(&target)),
                None => format!("{asked_prefix}{}", location_path(&target)),
            };
            Ok(axum::response::Redirect::permanent(&location).into_response())
        }
        Resolution::Serve(alias) => {
            tracing::debug!(
                alias = %alias.alias,
                source = %alias.source,
                "path alias: rewriting and forwarding"
            );
            let Ok(new_uri) = rewrite_uri(request.uri(), &alias.source) else {
                return Err(request);
            };
            // An alias may name any system path: a token that may not manage
            // the account may not reach it through an alias either.
            if let Some(auth) = request
                .extensions()
                .get::<crate::middleware::api_token::ApiTokenAuth>()
                && let Some(refusal) = auth.refusal(request.method(), new_uri.path())
            {
                return Ok(refusal);
            }
            *request.uri_mut() = new_uri;
            // Forward to the inner router with the rewritten URI
            Ok(router
                .as_ref()
                .clone()
                .oneshot(request)
                .await
                .unwrap_or_else(|err| match err {}))
        }
    }
}

/// An exact URL alias wins over a gather route with a parameter (B415a).
///
/// axum matches `/trips/{year}` before [`path_alias_fallback`] could ever see
/// `/trips/paris-2026`, an item's alias, so the gather would answer it with
/// `year = paris-2026`. For a request a gather route with a parameter would
/// answer (`routes::live` asks before routing it), this looks the requested
/// path up first, on the stages the fallback would read (the session's stage
/// for a viewer who may read it, then Live), and when an exact alias is there
/// answers as the fallback would: its source served from `router` (the
/// kernel routes, then the live routes), or the redirect to the source's own
/// alias in the prefix's language. Only an alias in the language the request
/// is read in, or in the site's default language, wins: an alias in some
/// other language does not take a valid gather page from the readers of this
/// one, nor hide an eligible alias at the same path. The request back
/// otherwise, for the gather.
///
/// A gather route with no parameter is an exact path, matched like a kernel
/// route, and is never asked about. A kernel path cannot be aliased
/// ([`crate::services::reserved_path::is_reserved`]), and kernel routes are
/// matched before any live route, so no alias shadows one.
///
/// A single cache entry holds both candidates. A session stage the viewer may
/// not read is read as Live, so it neither serves the stage's aliases nor
/// hides Live's.
///
/// # Errors
///
/// The request, unchanged, when no exact alias wins: the gather serves it.
pub async fn alias_before_gather_route(
    state: &AppState,
    session: &Session,
    router: &Arc<axum::Router>,
    request: Request<Body>,
) -> Result<Response, Request<Body>> {
    let asked = Asked::of(state, &request);
    let lookup_language = asked.lookup_language();
    let default_language = state.default_language();
    let stage = crate::routes::helpers::session_stage(session)
        .await
        .unwrap_or(LIVE_STAGE_ID);
    // A stage the viewer may not read is no view of Live either: Live's
    // candidates are read as Live has them.
    let stage = if stage == LIVE_STAGE_ID {
        stage
    } else {
        let viewer = crate::routes::helpers::get_user_context(session, state).await;
        let readable = crate::routes::helpers::read_stages(state, &viewer, Some(stage)).await;
        if readable.first() == Some(&stage) {
            stage
        } else {
            LIVE_STAGE_ID
        }
    };
    let candidates = cached_exact_alias(
        state.db(),
        &asked.path,
        stage,
        lookup_language,
        &default_language,
    )
    .await;
    let found = candidates.staged.or(candidates.live);
    let Some(found) = found else {
        return Err(request);
    };
    answer(
        decide(found, asked.prefix_language.as_deref()),
        &asked.prefix,
        router,
        request,
    )
    .await
}

/// The item tasks reachable under an item's alias, as Drupal's `/<path>/edit`,
/// `/<path>/delete` and `/<path>/revisions` are under its system path.
const ITEM_TASKS: [&str; 3] = ["edit", "delete", "revisions"];

/// The item task page `path` stands for, when it is an item's alias followed
/// by one of [`ITEM_TASKS`]: `/blog/my-post/edit` is `/item/{id}/edit` when
/// `/blog/my-post` is that item's alias and the session's user may view the
/// item. `None` for anything else, without a query unless the last segment
/// is a task.
async fn item_task_target(
    state: &AppState,
    session: &Session,
    path: &str,
    stage_id: Uuid,
    language: &str,
) -> Option<String> {
    let (parent, task) = task_split(path)?;
    let found = lookup_alias(state.db(), parent, stage_id, language).await?;
    let source = found.alias.source;
    let id: Uuid = source.strip_prefix("/item/")?.parse().ok()?;
    let item = state.items().load(id).await.ok().flatten()?;
    let viewer = crate::routes::helpers::get_user_context(session, state).await;
    state
        .items()
        .check_access(&item, "view", &viewer)
        .await
        .unwrap_or(false)
        .then(|| format!("/item/{id}/{task}"))
}

/// `path` split into its parent and a trailing item task, if it ends in one.
fn task_split(path: &str) -> Option<(&str, &str)> {
    let (parent, task) = path.rsplit_once('/')?;
    (parent.len() > 1 && ITEM_TASKS.contains(&task)).then_some((parent, task))
}

/// The route a path names, without a language prefix: what a gate that runs
/// before the language is negotiated has to judge, or `/it/user/login` would
/// pass for another page than `/user/login`.
pub(crate) fn without_language_prefix(state: &AppState, path: &str) -> String {
    strip_language_prefix(path, &state.known_languages()).0
}

/// Strip a language prefix from the path if it matches a known language, the
/// default included (`/en/about` is `/about` in English; whether that address
/// is served or redirected is `negotiate_language`'s decision).
///
/// Returns `(stripped_path, Some(language_code))` if a prefix was found,
/// or `(original_path, None)` if no prefix matches.
pub(crate) fn strip_language_prefix(
    path: &str,
    known_languages: &[String],
) -> (String, Option<String>) {
    // Check if the path starts with /{lang}/ or is exactly /{lang}
    if let Some(trimmed) = path.strip_prefix('/') {
        let (candidate, rest) = if let Some(pos) = trimmed.find('/') {
            (&trimmed[..pos], &trimmed[pos..])
        } else {
            (trimmed, "/")
        };

        if known_languages.iter().any(|l| l == candidate) {
            return (rest.to_string(), Some(candidate.to_string()));
        }
    }

    (path.to_string(), None)
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// A lookup that fails (no database here) answers no alias for this
    /// request and leaves nothing in the cache, so the next request asks
    /// again rather than serving the gather, or Live, for five minutes.
    #[tokio::test]
    async fn a_failed_exact_alias_lookup_is_not_cached() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .acquire_timeout(Duration::from_millis(200))
            .connect_lazy("postgres://nobody:nothing@127.0.0.1:1/none")
            .unwrap();
        let stage = Uuid::now_v7();
        let found = cached_exact_alias(&pool, "/b415-unreachable", stage, "it", "en").await;
        assert!(found.staged.is_none() && found.live.is_none());
        let key = (
            None,
            (
                "/b415-unreachable".to_string(),
                stage,
                "it".to_string(),
                "en".to_string(),
            ),
        );
        assert!(EXACT_ALIASES.get(&key).is_none(), "a failure is not kept");
    }

    #[test]
    fn an_item_task_is_split_off_an_alias() {
        assert_eq!(task_split("/blog/post/edit"), Some(("/blog/post", "edit")));
        assert_eq!(task_split("/96/delete"), Some(("/96", "delete")));
        assert_eq!(task_split("/a/revisions"), Some(("/a", "revisions")));
        assert_eq!(task_split("/edit"), None);
        assert_eq!(task_split("/blog/post"), None);
        assert_eq!(task_split("/blog/post/view"), None);
    }

    #[test]
    fn test_rewrite_uri_simple() {
        let original: Uri = "/about-us".parse().unwrap();
        let result = rewrite_uri(&original, "/item/123").unwrap();
        assert_eq!(result.path(), "/item/123");
        assert_eq!(result.query(), None);
    }

    #[test]
    fn test_rewrite_uri_with_query() {
        let original: Uri = "/about-us?foo=bar".parse().unwrap();
        let result = rewrite_uri(&original, "/item/123").unwrap();
        assert_eq!(result.path(), "/item/123");
        assert_eq!(result.query(), Some("foo=bar"));
    }
}
