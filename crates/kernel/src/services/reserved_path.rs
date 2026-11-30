//! A path a blog owner may never claim with a redirect or an alias (BG4 part a).
//!
//! Without this check, a blog owner's own redirect or alias could shadow a
//! kernel path — `/user/login` redirected to an outside destination is a
//! phishing hole, not a configuration mistake. One function, used by both
//! `Redirect::create`/`update` and `UrlAliasService::create`/`update`, so
//! there is one place to extend the reserved list.
//!
//! This is an explicit reserved-prefix list, not "every path a registered
//! route answers": the kernel's routers are built once at startup and have
//! no index a plain function can query without a `Router` reference (see
//! `docs/design/hosted-tenancy.md` "Startup-only routers", a later part's
//! work). The prefixes below are exactly `check_redirect`'s own system-path
//! skip list (`crates/kernel/src/middleware/redirect.rs`) plus `/user` and
//! `/search`, so a write can never create a redirect or alias this run's own
//! `check_redirect` would have ignored anyway.

/// The path prefixes a stored source or alias may never start with, after
/// stripping a language prefix.
const RESERVED_PREFIXES: &[&str] = &[
    "/user", "/admin", "/api", "/static", "/files", "/file", "/install", "/oauth", "/health",
    "/search", "/cron",
];

/// Whether `path` is reserved: a kernel system path, checked after stripping
/// a leading language prefix (`/it/user/login` counts the same as
/// `/user/login` — a blog owner cannot route around this by adding one).
pub fn is_reserved_path(path: &str) -> bool {
    let stripped = strip_language_prefix(path);
    stripped == "/"
        || RESERVED_PREFIXES
            .iter()
            .any(|p| stripped == *p || stripped.starts_with(&format!("{p}/")))
}

/// Strip a two-letter (or `xx-XX`) language prefix: `/it/user/login` →
/// `/user/login`, `/user/login` → `/user/login` unchanged.
///
/// Deliberately narrower than the language-negotiation middleware's own
/// check (`known_languages.contains`, `crates/kernel/src/middleware/
/// language.rs`), which this context-free function cannot reach — there is
/// no `AppState` at a `Redirect::create`/`UrlAliasService::create` call
/// site, only a `PgPool`. Exactly two lowercase letters, optionally a `-`
/// and two more (`it`, `es`, `pt-BR`), is loose enough to catch a real
/// language code and tight enough that no reserved segment is ever this
/// shape: `/user`, `/admin`, `/api`, `/search` and the rest are all three
/// letters or more.
fn strip_language_prefix(path: &str) -> &str {
    let Some(rest) = path.strip_prefix('/') else {
        return path;
    };
    let Some((first, remainder)) = rest.split_once('/') else {
        return path;
    };
    let is_two_lowercase_letters =
        |s: &str| s.len() == 2 && s.chars().all(|c| c.is_ascii_lowercase());
    let is_language_like = is_two_lowercase_letters(first)
        || first
            .split_once('-')
            .is_some_and(|(lang, region)| is_two_lowercase_letters(lang) && region.len() == 2);
    if is_language_like {
        // Keep the leading slash so the remainder still looks like a path.
        match remainder.is_empty() {
            true => "/",
            false => {
                // Safe: `rest` is `path` minus its first byte ('/'), and
                // `first` is a prefix of `rest`, so `remainder` starts right
                // after `first` plus the separating '/'. Re-slicing from
                // `path` keeps the leading slash the stripped form needs.
                &path[first.len() + 1..]
            }
        }
    } else {
        path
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
        ] {
            assert!(is_reserved_path(path), "{path} should be reserved");
        }
    }

    #[test]
    fn a_language_prefix_does_not_bypass_the_check() {
        assert!(is_reserved_path("/it/user/login"));
        assert!(is_reserved_path("/es/admin/config"));
        assert!(is_reserved_path("/pt-BR/user/login"));
    }

    #[test]
    fn a_reserved_word_is_not_mistaken_for_a_language_code() {
        // "user" is 4 letters: long enough that the language-prefix check
        // must not treat it as one and strip it down to "/login" (which
        // is not reserved), masking the real reserved path "/user/login".
        assert!(is_reserved_path("/user/login"));
    }

    #[test]
    fn ordinary_blog_paths_are_not_reserved() {
        for path in ["/my-first-post", "/about", "/it/my-first-post"] {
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
