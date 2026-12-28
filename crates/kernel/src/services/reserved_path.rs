//! A path a site owner may never claim with a redirect or an alias (BG4 part a).
//!
//! Without this check, a site owner's own redirect or alias could shadow a
//! kernel path, `/user/login` redirected to an outside destination is a
//! phishing hole, not a configuration mistake. One function, [`is_reserved`],
//! used by `Redirect::create`/`update` and `UrlAliasService::create`,
//! `update` and `set_for_item`, so there is one place to extend the reserved
//! list. Operator-only writers (the Drupal importer, config import, pathauto
//! patterns an administrator sets, gather's canonical redirects) do not call
//! it: they are not a site owner's input.
//!
//! Under `/user` the rule is the kernel's account routes themselves
//! (`crate::routes::account`, the definition the router serves them from),
//! not the whole prefix: `/user/login` or `/user/verify/<token>` is refused,
//! a Drupal profile path such as `/user/1` is not (B426). An alias is
//! still refused for all of `/user` ([`is_reserved_alias`]): alias
//! resolution skips that prefix, so an alias there would never resolve.
//! Elsewhere it is an
//! explicit reserved-prefix list: the prefixes below are `check_redirect`'s
//! own system-path skip list (`crates/kernel/src/middleware/redirect.rs`)
//! plus `/search`, `/cron`, `/_tenant` and `/_theme`, so a write can never create a
//! redirect or alias `check_redirect` would have ignored anyway.

/// The path prefixes a stored source or alias may never start with, after
/// stripping a language prefix.
const RESERVED_PREFIXES: &[&str] = &[
    "/admin",
    "/api",
    "/static",
    "/files",
    "/file",
    "/install",
    "/oauth",
    "/health",
    "/search",
    "/cron",
    "/_tenant",
    "/_theme",
    "/_in",
    "/.well-known/oauth-protected-resource",
    "/.well-known/oauth-authorization-server",
];

/// The first segment of each path in [`RESERVED_PREFIXES`]: names no plugin
/// may have ([`crate::plugin::names`]).
#[cfg(test)]
pub(crate) fn first_segments() -> Vec<&'static str> {
    RESERVED_PREFIXES
        .iter()
        .filter_map(|prefix| prefix.split('/').nth(1))
        .collect()
}

/// Whether `path` itself, taken literally, is a kernel system path.
///
/// No language prefix is stripped here; [`is_reserved`] does that, against
/// the site's real languages.
pub fn is_reserved_path(path: &str) -> bool {
    path == "/"
        || crate::routes::account::is_account_route(path)
        || RESERVED_PREFIXES.iter().any(|p| {
            path == *p
                || path
                    .strip_prefix(p)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
}

/// Whether `path` is reserved, either as written or once a leading language
/// prefix is stripped (`/it/user/login` counts the same as `/user/login`, so
/// a site owner cannot route around the check by adding one).
///
/// The prefix is stripped only when it names a language of the site, as the
/// language-negotiation middleware strips it before a redirect or alias is
/// looked up (`crates/kernel/src/middleware/language.rs`,
/// `UrlPrefixNegotiator`), so `/tv/search` on a site with no `tv` language
/// stays an ordinary path. One `language` lookup, made only when the rest of
/// the path would be reserved; never on the request path.
pub async fn is_reserved(pool: &sqlx::PgPool, path: &str) -> anyhow::Result<bool> {
    reserved_by(pool, path, is_reserved_path).await
}

/// Whether `path` is one of the kernel's account routes, as written or once
/// a leading site language prefix is stripped, as [`is_reserved`] judges
/// it. For the Drupal importer, an operator's writer that may claim any
/// other path but never a page the kernel serves under `/user`.
pub async fn is_account_route<'e, E>(executor: E, path: &str) -> anyhow::Result<bool>
where
    E: sqlx::PgExecutor<'e>,
{
    reserved_by(executor, path, crate::routes::account::is_account_route).await
}

/// `test(path)`, or `test` of the rest of `path` when its first segment is
/// a language of the site.
async fn reserved_by<'e, E>(executor: E, path: &str, test: fn(&str) -> bool) -> anyhow::Result<bool>
where
    E: sqlx::PgExecutor<'e>,
{
    if test(path) {
        return Ok(true);
    }
    let Some((candidate, rest)) = split_first_segment(path) else {
        return Ok(false);
    };
    if !test(rest) {
        return Ok(false);
    }
    let found: Option<i32> = sqlx::query_scalar("SELECT 1 FROM language WHERE id = $1")
        .bind(candidate)
        .fetch_optional(executor)
        .await?;
    Ok(found.is_some())
}

/// Whether `path`, taken literally, may not be a URL alias: everything
/// [`is_reserved_path`] refuses, and all of `/user`. Alias resolution skips
/// `/user` (`crate::middleware::path_alias`), so an alias there would never
/// resolve and every link built from it would answer 404.
pub fn is_reserved_alias_path(path: &str) -> bool {
    is_reserved_path(path) || path == "/user" || path.starts_with("/user/")
}

/// [`is_reserved`] for a URL alias: [`is_reserved_alias_path`], as written
/// or behind a site language prefix.
pub async fn is_reserved_alias(pool: &sqlx::PgPool, path: &str) -> anyhow::Result<bool> {
    reserved_by(pool, path, is_reserved_alias_path).await
}

/// For an admin form: push a validation error on `field` when `path` is
/// reserved, so the form shows why it was refused rather than a server
/// error. `path` is a submitted alias or redirect source; a query string is
/// ignored and a missing leading slash added, as the services do before
/// their own (authoritative) check.
pub async fn check_form_field(
    pool: &sqlx::PgPool,
    field: &str,
    path: &str,
    errors: &mut Vec<crate::form::ValidationError>,
) {
    check_field(pool, field, path, errors, is_reserved_path).await;
}

/// [`check_form_field`] for an alias field: refuses all of `/user` too
/// ([`is_reserved_alias_path`]).
pub async fn check_alias_form_field(
    pool: &sqlx::PgPool,
    field: &str,
    path: &str,
    errors: &mut Vec<crate::form::ValidationError>,
) {
    check_field(pool, field, path, errors, is_reserved_alias_path).await;
}

async fn check_field(
    pool: &sqlx::PgPool,
    field: &str,
    path: &str,
    errors: &mut Vec<crate::form::ValidationError>,
    test: fn(&str) -> bool,
) {
    let path = path.trim();
    let path = path.split_once('?').map_or(path, |(p, _)| p);
    if path.is_empty() {
        return;
    }
    let path = crate::services::url_alias::normalize_path(path);
    if reserved_by(pool, &path, test).await.unwrap_or(false) {
        errors.push(crate::form::ValidationError::field(
            field,
            format!("{path} is a kernel path and cannot be used here."),
        ));
    }
}

/// `/it/user/login` → `("it", "/user/login")`, `/it` → `("it", "/")`.
/// `None` for a path with no first segment.
fn split_first_segment(path: &str) -> Option<(&str, &str)> {
    let trimmed = path.strip_prefix('/')?;
    match trimmed.find('/') {
        Some(pos) => Some((&trimmed[..pos], &trimmed[pos..])),
        None if !trimmed.is_empty() => Some((trimmed, "/")),
        None => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn kernel_paths_are_reserved() {
        for path in [
            "/user/login",
            "/user",
            "/admin/config",
            "/api/v1/items",
            "/search",
            "/health",
            "/_tenant/domain-allowed",
        ] {
            assert!(is_reserved_path(path), "{path} should be reserved");
        }
    }

    #[test]
    fn a_language_prefix_splits_off_for_the_language_lookup() {
        assert_eq!(
            split_first_segment("/it/user/login"),
            Some(("it", "/user/login"))
        );
        assert_eq!(
            split_first_segment("/pt-BR/admin/config"),
            Some(("pt-BR", "/admin/config"))
        );
        assert_eq!(split_first_segment("/it"), Some(("it", "/")));
        assert_eq!(split_first_segment("/"), None);
    }

    #[test]
    fn ordinary_site_paths_are_not_reserved() {
        for path in [
            "/my-first-post",
            "/about",
            "/it/my-first-post",
            "/tv/search",
            "/usermanual",
        ] {
            assert!(!is_reserved_path(path), "{path} should not be reserved");
        }
    }

    #[test]
    fn the_site_root_is_reserved() {
        // A site's content lives under its own paths; the root is the
        // kernel's front-page dispatch, not a thing to redirect away from.
        assert!(is_reserved_path("/"));
    }

    #[test]
    fn a_path_that_merely_contains_user_is_not_caught_by_accident() {
        assert!(!is_reserved_path("/user-guide"));
    }

    #[test]
    fn every_path_under_user_is_reserved_for_an_alias() {
        for path in ["/user", "/user/1", "/user/1/track", "/user/login"] {
            assert!(is_reserved_alias_path(path), "{path}");
        }
        assert!(!is_reserved_alias_path("/user-guide"));
        assert!(!is_reserved_alias_path("/about"));
    }

    #[test]
    fn a_drupal_profile_path_is_not_reserved() {
        for path in ["/user/1", "/user/1/track", "/user/1/track/feed"] {
            assert!(!is_reserved_path(path), "{path} should not be reserved");
        }
    }

    #[test]
    fn a_parameterised_account_route_is_reserved() {
        for path in [
            "/user/verify/some-token",
            "/user/password-reset/some-token",
            "/user/0190a3c4-1b2c-7d3e-8f40-123456789abc",
        ] {
            assert!(is_reserved_path(path), "{path} should be reserved");
        }
    }
}
