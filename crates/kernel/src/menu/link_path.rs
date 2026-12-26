//! Where a menu link may lead.
//!
//! One rule for every way a link is written: the menu screens, the tools and
//! a config import. A link leads to a page of this site, by a path beginning
//! with one `/`, or off it, by a whole `http`, `https` or `mailto` address.
//! Any other scheme is refused, since the value becomes an `href`.
//!
//! What this does **not** do is check that a path resolves. The kernel's
//! router is an axum `Router`, which cannot be enumerated, and half the paths a
//! site wants in a menu are content aliases created after the link is.

/// The longest path the `menu_link` table holds.
const PATH_MAX: usize = 512;

/// The schemes a link off the site may have.
const SCHEMES: [&str; 3] = ["http", "https", "mailto"];

/// The scheme `path` begins with, in lower case: what is before the first `:`
/// when that could be a scheme.
fn scheme_of(path: &str) -> Option<String> {
    let (scheme, _) = path.split_once(':')?;
    let mut chars = scheme.chars();
    (chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')))
    .then(|| scheme.to_ascii_lowercase())
}

/// Whether a link to `path` leaves the site: a whole `http`, `https` or
/// `mailto` address. Such a link is never the current page, is in no language
/// of the site's and is hidden by no access check of it.
pub fn leaves_site(path: &str) -> bool {
    !path.starts_with('/') && scheme_of(path).is_some_and(|s| SCHEMES.contains(&s.as_str()))
}

/// `path` as a link may store it, or why it may not.
///
/// # Errors
///
/// What to tell the person who wrote it.
pub fn validate(path: &str) -> Result<String, &'static str> {
    let path = path.trim();
    if path.is_empty() {
        return Err("Path is required.");
    }
    if path.starts_with("//") {
        return Err(
            "Path must not begin with '//': that is a protocol-relative URL pointing off site.",
        );
    }
    let external = leaves_site(path);
    if !external && !path.starts_with('/') {
        return Err(
            "Path must be a local absolute path beginning with '/', for example /about, or a \
             whole address beginning with https://, http:// or mailto:.",
        );
    }
    if path.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err("Path must not contain whitespace or control characters.");
    }
    // A browser reads a backslash as a slash, so `/\host` is `//host`.
    if path.contains('\\') {
        return Err("Path must not contain a backslash.");
    }
    if path
        .split(['/', '?', '#'])
        .any(|segment| segment.to_ascii_lowercase().replace("%2e", ".") == "..")
    {
        return Err("Path must not contain '..'.");
    }
    if path.len() > PATH_MAX {
        return Err("Path must be 512 characters or fewer.");
    }
    if external && !is_whole_address(path) {
        return Err(
            "A web address needs its host, as in https://example.com/, and an email address its \
             name, as in mailto:name@example.com.",
        );
    }
    Ok(path.to_string())
}

/// Whether an address off the site says where it leads: `http` and `https`
/// need `//` and a host, which a browser would otherwise take from the page's
/// own address, and `mailto` somebody to write to.
fn is_whole_address(address: &str) -> bool {
    let Some((scheme, rest)) = address.split_once(':') else {
        return false;
    };
    if scheme.eq_ignore_ascii_case("mailto") {
        let to = rest.split('?').next().unwrap_or_default();
        return to
            .split_once('@')
            .is_some_and(|(name, host)| !name.is_empty() && !host.is_empty());
    }
    rest.strip_prefix("//")
        .is_some_and(|rest| !rest.is_empty() && !rest.starts_with(['/', '?', '#']))
        && url::Url::parse(address).is_ok_and(|url| url.host_str().is_some_and(|h| !h.is_empty()))
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_local_absolute_path_is_accepted_and_trimmed() {
        assert_eq!(validate("  /about  ").unwrap(), "/about");
        assert_eq!(validate("/").unwrap(), "/");
        assert_eq!(validate("/a?b=c:d#e").unwrap(), "/a?b=c:d#e");
        assert_eq!(validate("/a:b").unwrap(), "/a:b");
    }

    #[test]
    fn a_whole_address_off_the_site_is_accepted() {
        for address in [
            "https://example.com/",
            "http://example.com",
            "HTTPS://example.com/a?b#c",
            "mailto:hello@example.com?subject=Hi",
        ] {
            assert_eq!(validate(address).unwrap(), address);
            assert!(leaves_site(address), "{address}");
        }
        for path in ["/", "/https://example.com", "/mailto:a@b", "about", ""] {
            assert!(!leaves_site(path), "{path}");
        }
    }

    #[test]
    fn anything_else_is_refused_with_the_reason_that_fits() {
        // The message matters, not just the refusal: it is the only thing the
        // person filling in the form has to go on.
        for (bad, expected) in [
            ("//example.com/", "protocol-relative"),
            ("/\\example.com/", "backslash"),
            ("about", "absolute path"),
            ("javascript:alert(1)", "absolute path"),
            ("JaVaScRiPt://example.com/", "absolute path"),
            ("data:text/html,x", "absolute path"),
            ("ftp://example.com/", "absolute path"),
            ("/a/../../etc/passwd", "must not contain"),
            ("/a/%2e%2E/b", "must not contain"),
            ("https://example.com/../a", "must not contain"),
            ("/a b", "whitespace"),
            ("https://example.com/a b", "whitespace"),
            ("https://", "needs its host"),
            ("https:///a", "needs its host"),
            ("https:example.com", "needs its host"),
            ("https:/example.com", "needs its host"),
            ("mailto:", "needs its host"),
            ("mailto:?subject=a@b", "needs its host"),
            ("", "required"),
            ("   ", "required"),
        ] {
            let Err(error) = validate(bad) else {
                panic!("{bad:?} must not be accepted as a menu path");
            };
            assert!(
                error.contains(expected),
                "{bad:?} should be refused for {expected:?}, got: {error}"
            );
        }
    }
}
