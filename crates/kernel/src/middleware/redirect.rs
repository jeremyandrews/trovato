//! Redirect middleware.
//!
//! Checks the redirect table before alias resolution.
//! If a redirect is found, returns an HTTP redirect response.
//!
//! Three things an old link needs:
//!
//! - **A redirect keeps the query string** (B160). `/old?page=2` redirected to
//!   `/new` lost its `?page=2`; it now lands on `/new?page=2`.
//! - **Drupal's non-clean URLs work** (B160). A Drupal site without clean URLs
//!   published every link as `/?q=node/96`, which reached Trovato's front page.
//!   A request for the site root with a `q` that names a path is that path:
//!   it follows that path's redirect when there is one, and otherwise is sent
//!   to the path itself, with any other query parameters kept.
//! - **A redirect can match a source's query string** (B164). A legacy
//!   `/article.php?sid=123` and `/article.php?sid=456` are different pages
//!   on the old site, so each can redirect to its own destination: the
//!   request's path plus its normalized query is matched first, falling
//!   back to the path alone, which is byte-for-byte how a path-only
//!   redirect matched before this (every existing redirect has no query, so
//!   this fallback is all they ever used).

use axum::{
    body::Body,
    extract::State,
    http::{Request, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
};

use crate::middleware::language::ResolvedLanguage;
use crate::services::redirect::{sends_to_itself, validate_redirect_destination};
use crate::state::AppState;

/// System paths `check_redirect` never redirects, whether asked for directly
/// or through a Drupal `?q=`.
///
/// The kernel's account routes close a phishing hole: this middleware runs
/// ahead of the handler, so a stored redirect whose source is `/user/login`
/// would otherwise win over the real route and send a visitor to someone's
/// own redirect destination instead of the kernel's login page. They come
/// from `routes::account`, the same definition the router serves them from,
/// so a new account route is protected with no edit here. Any other path
/// under `/user` (a Drupal `/user/1`, `/user/1/track`) is an ordinary path
/// and its stored redirect is served (B426; PR 410 had skipped all of
/// `/user`). See `services::reserved_path`, which refuses storing a redirect
/// or alias source on an account route in the first place; this skip is the
/// second half of that fix, for any row written before the refusal existed
/// or by direct SQL.
pub(crate) fn skips_redirects(path: &str) -> bool {
    path.starts_with("/admin")
        || path.starts_with("/api")
        || path.starts_with("/static")
        || crate::routes::theme_sheet::is_sheet_path(path)
        || crate::routes::inbound::is_intake_path(path)
        || path.starts_with("/files")
        || path.starts_with("/file")
        || path.starts_with("/install")
        || path.starts_with("/oauth")
        || path.starts_with("/.well-known/oauth-")
        || crate::routes::account::is_account_route(path)
        || crate::routes::health::is_probe_path(path)
        || path == "/"
}

/// Whether `path` is a kernel account route behind a site language prefix
/// (`/it/user/login`). A direct request never needs this: language
/// negotiation runs outside this middleware and has already stripped the
/// prefix. A Drupal `/?q=it/user/login` names the prefixed path itself, so
/// it is judged here, against the site's languages, before any stored row
/// for it is looked up.
fn is_language_prefixed_account_route(path: &str, languages: &[String]) -> bool {
    let Some(rest) = path.strip_prefix('/') else {
        return false;
    };
    let Some((first, tail)) = rest.split_once('/') else {
        return false;
    };
    languages.iter().any(|l| l == first)
        && crate::routes::account::is_account_route(&format!("/{tail}"))
}

/// The path a Drupal non-clean URL names (`/?q=node/96` → `/node/96`), and the
/// rest of its query string, for a request at the site root.
///
/// `None` when there is no `q`, or it is empty, or it is not a plain site path:
/// anything that could leave the site (`//host`, a scheme, a backslash, a
/// control character) is refused rather than redirected to.
pub(crate) fn drupal_q_path(query: Option<&str>) -> Option<(String, Option<String>)> {
    let query = query?;
    let mut q: Option<String> = None;
    let mut rest: Vec<&str> = Vec::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        if key == "q" && q.is_none() {
            let value = value.replace('+', " ");
            q = Some(urlencoding::decode(&value).ok()?.into_owned());
        } else {
            rest.push(pair);
        }
    }
    let q = q?;
    let q = q.trim();
    if q.starts_with("//") {
        return None;
    }
    let q = q.trim_start_matches('/');
    if q.is_empty() || q.contains("://") || q.contains('\\') || q.chars().any(char::is_control) {
        return None;
    }
    let path = format!("/{}", q.split(['?', '#']).next().unwrap_or(q));
    let rest = (!rest.is_empty()).then(|| rest.join("&"));
    Some((path, rest))
}

/// `destination` with the request's query string kept: appended with `?`, or
/// with `&` when the destination carries a query of its own, before any
/// fragment.
pub(crate) fn with_query(destination: &str, query: Option<&str>) -> String {
    let Some(query) = query.filter(|q| !q.is_empty()) else {
        return destination.to_string();
    };
    let (base, fragment) = match destination.split_once('#') {
        Some((base, fragment)) => (base, Some(fragment)),
        None => (destination, None),
    };
    let joiner = if base.contains('?') { '&' } else { '?' };
    match fragment {
        Some(fragment) => format!("{base}{joiner}{query}#{fragment}"),
        None => format!("{base}{joiner}{query}"),
    }
}

/// A redirect response to `location`, CR and LF removed so nothing can be
/// injected into the `Location` header.
fn redirect_to(status: StatusCode, location: &str) -> Response {
    let safe: String = location
        .chars()
        .filter(|c| *c != '\r' && *c != '\n')
        .collect();
    (status, [("Location", safe)]).into_response()
}

/// The status a stored redirect answers with.
fn status_of(code: i16) -> StatusCode {
    match code {
        302 => StatusCode::FOUND,
        303 => StatusCode::SEE_OTHER,
        307 => StatusCode::TEMPORARY_REDIRECT,
        308 => StatusCode::PERMANENT_REDIRECT,
        _ => StatusCode::MOVED_PERMANENTLY, // 301 default
    }
}

/// Where a stored redirect sends a request.
enum Location<'a> {
    /// The destination stored, or the target item's address now.
    To(std::borrow::Cow<'a, str>),
    /// The target item is not one this visitor may view: the site's 404,
    /// which says nothing of its address (BG15w).
    NotFound,
    /// A stored destination that is not safe to send anyone to, or that
    /// would send the request back to itself; why, for the log.
    Refused(&'static str),
}

/// Where `redirect` sends this request, in `language`.
///
/// A redirect whose target is an item is resolved here, per request, never
/// cached: the item's alias may change and its access may differ per visitor.
/// It answers the item's current alias in `language` (or `/item/{id}` when it
/// has none) when the visitor may view the item, by the item page's own check
/// (`ItemService::check_access`), and [`Location::NotFound`] otherwise. Only
/// such a redirect reads the session; a redirect to a destination runs no
/// statement here, and borrows its destination.
async fn location_of<'a>(
    state: &AppState,
    session: Option<&tower_sessions::Session>,
    redirect: &'a crate::services::redirect::Redirect,
    language: &str,
) -> Location<'a> {
    let Some(item_id) = redirect.target_item_id else {
        return if !validate_redirect_destination(&redirect.destination) {
            Location::Refused("refusing redirect with unsafe destination")
        } else if sends_to_itself(&redirect.source, &redirect.destination) {
            Location::Refused("refusing redirect to its own source")
        } else {
            Location::To(std::borrow::Cow::Borrowed(&redirect.destination))
        };
    };
    let viewer = match session {
        Some(session) => crate::routes::helpers::get_user_context(session, state).await,
        None => crate::routes::helpers::anonymous_user_context(state).await,
    };
    let item = match state.items().load(item_id).await {
        Ok(Some(item)) => item,
        Ok(None) => return Location::NotFound,
        Err(e) => {
            tracing::warn!(item_id = %item_id, error = %e, "a redirect's target item could not be read");
            return Location::NotFound;
        }
    };
    match state.items().check_access(&item, "view", &viewer).await {
        Ok(true) => Location::To(std::borrow::Cow::Owned(
            crate::routes::helpers::item_path_in(state, item_id, language).await,
        )),
        Ok(false) => Location::NotFound,
        Err(e) => {
            tracing::warn!(item_id = %item_id, error = %e, "a redirect's target item could not be checked");
            Location::NotFound
        }
    }
}

/// The answer of `redirect`, sent to `location`. A redirect to an item is
/// decided per request (the item's alias, and whether this visitor may view
/// it), so its answer tells every cache, a browser's and a shared one, to ask
/// again before reusing it, whatever its status: a stored 301 would keep
/// sending to an alias the item no longer has.
fn answer(redirect: &crate::services::redirect::Redirect, location: &str) -> Response {
    let mut response = redirect_to(status_of(redirect.status_code), location);
    if redirect.target_item_id.is_some() {
        response.headers_mut().insert(
            axum::http::header::CACHE_CONTROL,
            axum::http::HeaderValue::from_static("private, no-cache"),
        );
    }
    response
}

/// The site's 404, for a redirect to an item the visitor may not view.
fn not_found() -> Response {
    crate::error::AppError::with_status(StatusCode::NOT_FOUND, "Item not found").into_response()
}

/// Middleware to check for URL redirects.
///
/// Runs before path alias resolution. If the incoming path matches
/// a redirect record, returns an HTTP redirect (301/302/etc.).
pub async fn check_redirect(
    State(state): State<AppState>,
    request: Request<Body>,
    next: Next,
) -> Response {
    let path = request.uri().path();
    let query = request.uri().query();

    let default_language = state.default_language();
    let language = request
        .extensions()
        .get::<ResolvedLanguage>()
        .map(|l| l.0.as_str())
        .unwrap_or(&default_language);

    // A Drupal non-clean URL: the site root (as requested, before a configured
    // front page replaced it) with `?q=` naming a path.
    let at_root = path == "/"
        || path == "/index.php"
        || request
            .extensions()
            .get::<crate::middleware::RequestedPath>()
            .is_some_and(|requested| requested.0 == "/" || requested.0 == "/index.php");
    if at_root && let Some((old_path, rest)) = drupal_q_path(query) {
        // The path's own redirect, in one hop, when there is one; otherwise
        // the path itself, where routing and aliases take over.
        // A kernel path is never redirected through this entry point either:
        // `/?q=user/login` reaches the real login route, whatever an older
        // stored redirect for `/user/login` says.
        if !skips_redirects(&old_path)
            && !is_language_prefixed_account_route(&old_path, &state.known_languages())
            && let Some(cache) = state.redirect_cache()
            && let Ok(Some(redirect)) = cache
                .find(
                    state.db(),
                    crate::services::redirect::without_trailing_slash(&old_path),
                    language,
                )
                .await
        {
            let session = request.extensions().get::<tower_sessions::Session>();
            match location_of(&state, session, &redirect, language).await {
                Location::To(location) => {
                    return answer(&redirect, &with_query(&location, rest.as_deref()));
                }
                Location::NotFound => return not_found(),
                Location::Refused(why) => {
                    tracing::warn!(source = %redirect.source, destination = %redirect.destination, "{why}");
                }
            }
        }
        return redirect_to(
            StatusCode::MOVED_PERMANENTLY,
            &with_query(&old_path, rest.as_deref()),
        );
    }

    // Skip system paths that don't need redirect checking.
    if skips_redirects(path) {
        return next.run(request).await;
    }

    // Fail closed for a direct request: a route the router matched under
    // `/user` that the account definition does not know is still a kernel
    // page. (A known pattern was already judged above, with its parameters:
    // `/user/{id}` matched for `/user/1` is not a kernel page.) A `/?q=` link
    // and the writers know only the definition, so every `/user` route
    // belongs in it.
    if let Some(matched) = request.extensions().get::<axum::extract::MatchedPath>() {
        let pattern = matched.as_str();
        if (pattern == "/user" || pattern.starts_with("/user/"))
            && !crate::routes::account::is_account_pattern(pattern)
        {
            return next.run(request).await;
        }
    }

    // Skip when the redirects plugin is disabled
    let Some(cache) = state.redirect_cache() else {
        return next.run(request).await;
    };

    // Look up redirect via cache (avoids DB hit on every request): the exact
    // path plus its normalized query first, then the path alone (B164).
    let redirect = match cache
        .find_for_request(state.db(), path, query, language)
        .await
    {
        Ok(Some(r)) => r,
        Ok(None) => return next.run(request).await,
        Err(e) => {
            tracing::debug!(path = %path, error = %e, "redirect lookup failed");
            return next.run(request).await;
        }
    };

    tracing::debug!(
        source = %redirect.source,
        destination = %redirect.destination,
        status = redirect.status_code,
        "found redirect"
    );

    // Defense-in-depth: validate destination even though it's checked at write time.
    // Protects against direct DB manipulation or migration bugs. A target
    // item is resolved here, for this visitor (BG15w).
    let session = request.extensions().get::<tower_sessions::Session>();
    let location = match location_of(&state, session, &redirect, language).await {
        Location::To(location) => location,
        Location::NotFound => return not_found(),
        Location::Refused(why) => {
            tracing::warn!(
                source = %redirect.source,
                destination = %redirect.destination,
                "{why}"
            );
            return next.run(request).await;
        }
    };

    // A path-only redirect's destination gets the request's query appended,
    // unchanged (B160). A redirect whose own source named a query already
    // encodes the exact destination that query meant; appending it again
    // would double it up, so it is not forwarded a second time (B164).
    let forwarded_query = if redirect.source.contains('?') {
        None
    } else {
        query
    };
    answer(&redirect, &with_query(&location, forwarded_query))
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// The stylesheet route skips redirects; a sibling path such as
    /// `/_themes` is an ordinary path whose stored redirect is served.
    #[test]
    fn only_the_stylesheet_route_itself_skips_redirects() {
        assert!(skips_redirects("/_theme"));
        assert!(skips_redirects(&format!("/_theme/{}.css", "a".repeat(64))));
        assert!(!skips_redirects("/_themes"));
        assert!(!skips_redirects("/_themes/old-post"));
        assert!(!skips_redirects("/_theme-archive"));
    }

    #[test]
    fn system_paths_are_skipped() {
        for path in [
            "/admin/content",
            "/api/v1/items",
            "/static/css/app.css",
            "/files/x.png",
            "/file/x.png",
            "/install",
            "/oauth/authorize",
            "/.well-known/oauth-protected-resource/mcp",
            "/.well-known/oauth-authorization-server",
            "/",
        ] {
            assert!(skips_redirects(path), "{path}");
        }
        assert!(!skips_redirects("/some/broken/link"));
    }

    #[test]
    fn status_code_mapping() {
        assert_eq!(status_of(301), StatusCode::MOVED_PERMANENTLY);
        assert_eq!(status_of(302), StatusCode::FOUND);
        assert_eq!(status_of(307), StatusCode::TEMPORARY_REDIRECT);
        assert_eq!(status_of(0), StatusCode::MOVED_PERMANENTLY);
    }

    #[test]
    fn crlf_sanitization() {
        let response = redirect_to(StatusCode::FOUND, "/new-page\r\nX-Injected: value");
        let location = response
            .headers()
            .get("Location")
            .unwrap()
            .to_str()
            .unwrap();
        assert_eq!(location, "/new-pageX-Injected: value");
    }

    #[test]
    fn a_redirect_keeps_the_query_string() {
        assert_eq!(with_query("/new", Some("page=2")), "/new?page=2");
        assert_eq!(with_query("/new?a=1", Some("page=2")), "/new?a=1&page=2");
        assert_eq!(with_query("/new#top", Some("page=2")), "/new?page=2#top");
        assert_eq!(with_query("/new", None), "/new");
        assert_eq!(with_query("/new", Some("")), "/new");
    }

    #[test]
    fn a_language_prefixed_account_route_is_recognised() {
        let languages = ["en".to_string(), "it".to_string()];
        assert!(is_language_prefixed_account_route(
            "/it/user/login",
            &languages
        ));
        assert!(is_language_prefixed_account_route("/it/user", &languages));
        assert!(!is_language_prefixed_account_route(
            "/it/user/1",
            &languages
        ));
        assert!(!is_language_prefixed_account_route(
            "/tv/user/login",
            &languages
        ));
        assert!(!is_language_prefixed_account_route(
            "/user/login",
            &languages
        ));
    }

    #[test]
    fn a_drupal_q_url_names_its_path() {
        assert_eq!(
            drupal_q_path(Some("q=node/96")),
            Some(("/node/96".to_string(), None))
        );
        assert_eq!(
            drupal_q_path(Some("q=node%2F96&page=1")),
            Some(("/node/96".to_string(), Some("page=1".to_string())))
        );
        assert_eq!(
            drupal_q_path(Some("page=1&q=taxonomy/term/3")),
            Some(("/taxonomy/term/3".to_string(), Some("page=1".to_string())))
        );
        assert_eq!(drupal_q_path(Some("page=1")), None);
        assert_eq!(drupal_q_path(Some("q=")), None);
        assert_eq!(drupal_q_path(None), None);
    }

    #[test]
    fn a_q_that_could_leave_the_site_is_refused() {
        for q in [
            "q=//evil.example",
            "q=https://evil.example",
            "q=%2F%2Fevil.example",
            "q=/%5Cevil.example",
            "q=%5C%5Cevil.example",
            "q=node%0D%0ASet-Cookie:x",
        ] {
            assert_eq!(drupal_q_path(Some(q)), None, "{q}");
        }
    }
}
