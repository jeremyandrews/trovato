//! A path a blog owner may never claim with a redirect or an alias (BG4 part a).
//!
//! Without this check, a blog owner's own redirect or alias could shadow a
//! kernel path, `/user/login` redirected to an outside destination is a
//! phishing hole, not a configuration mistake. One function, [`is_reserved`],
//! used by `Redirect::create`/`update` and `UrlAliasService::create`,
//! `update` and `set_for_item`, so there is one place to extend the reserved
//! list. Operator-only writers (the Drupal importer, config import, pathauto
//! patterns an administrator sets, gather's canonical redirects) do not call
//! it: they are not a blog owner's input.
//!
//! This is an explicit reserved-prefix list, not "every path a registered
//! route answers": the kernel's routers are built once at startup and have
//! no index a plain function can query without a `Router` reference (see
//! `docs/design/hosted-tenancy.md` "Startup-only routers", a later part's
//! work). The prefixes below are exactly `check_redirect`'s own system-path
//! skip list (`crates/kernel/src/middleware/redirect.rs`) plus `/user`,
//! `/search`, `/cron` and `/_tenant`, so a write can never create a redirect
//! or alias `check_redirect` would have ignored anyway.

/// The path prefixes a stored source or alias may never start with, after
/// stripping a language prefix.
const RESERVED_PREFIXES: &[&str] = &[
    "/user", "/admin", "/api", "/static", "/files", "/file", "/install", "/oauth", "/health",
    "/search", "/cron", "/_tenant",
];

/// Whether `path` itself, taken literally, is a kernel system path.
///
/// No language prefix is stripped here; [`is_reserved`] does that, against
/// the site's real languages.
pub fn is_reserved_path(path: &str) -> bool {
    path == "/"
        || RESERVED_PREFIXES.iter().any(|p| {
            path == *p
                || path
                    .strip_prefix(p)
                    .is_some_and(|rest| rest.starts_with('/'))
        })
}

/// Whether `path` is reserved, either as written or once a leading language
/// prefix is stripped (`/it/user/login` counts the same as `/user/login`, so
/// a blog owner cannot route around the check by adding one).
///
/// The prefix is stripped only when it names a language of the site, as the
/// language-negotiation middleware strips it before a redirect or alias is
/// looked up (`crates/kernel/src/middleware/language.rs`,
/// `UrlPrefixNegotiator`), so `/tv/search` on a site with no `tv` language
/// stays an ordinary path. One `language` lookup, made only when the rest of
/// the path would be reserved; never on the request path.
pub async fn is_reserved(pool: &sqlx::PgPool, path: &str) -> anyhow::Result<bool> {
    if is_reserved_path(path) {
        return Ok(true);
    }
    let Some((candidate, rest)) = split_first_segment(path) else {
        return Ok(false);
    };
    if !is_reserved_path(rest) {
        return Ok(false);
    }
    Ok(crate::models::Language::find_by_id(pool, candidate)
        .await?
        .is_some())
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
    let path = path.trim();
    let path = path.split_once('?').map_or(path, |(p, _)| p);
    if path.is_empty() {
        return;
    }
    let path = crate::services::url_alias::normalize_path(path);
    if is_reserved(pool, &path).await.unwrap_or(false) {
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
    fn a_reserved_word_is_not_mistaken_for_a_language_code() {
        // The literal check runs first, so "/user/login" is reserved before
        // any language lookup could consider "user" as a prefix.
        assert!(is_reserved_path("/user/login"));
    }

    #[test]
    fn ordinary_blog_paths_are_not_reserved() {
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
        // A blog's content lives under its own paths; the root is the
        // kernel's front-page dispatch, not a thing to redirect away from.
        assert!(is_reserved_path("/"));
    }

    #[test]
    fn a_path_that_merely_contains_user_is_not_caught_by_accident() {
        assert!(!is_reserved_path("/user-guide"));
    }
}
