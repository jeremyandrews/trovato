//! Where a site's files live in the file store (hosted tenancy part S16,
//! `docs/design/hosted-tenancy.md`, "Files per site").
//!
//! Every object a site's files occupy is under one prefix, the site's id in
//! its simple form (`local://{site}/...`), so moving a site copies one prefix.
//! An upload has always been stored there (`FileService::new_storage_uri`);
//! these are the rules the other writers share: an import's `file` record, a
//! config import keeping the URI its export carried, and image style
//! derivatives, which go under their original's prefix.
//!
//! A file whose address differs from its storage key carries the address in
//! `file_managed.public_path`, a `/files/...` URL path ([`public_path_of`]).

use uuid::Uuid;

use crate::middleware::TenantResolution;
use crate::models::tenant::DEFAULT_TENANT_ID;

/// The prefix an import places `tenant`'s files under: the site's id, simple
/// form, on a `host` mode install for any site but the network's own; `None`
/// elsewhere, where the record's path is the storage key as before (a single
/// site, in the `default` and `header` modes, changes nothing).
pub fn site_prefix(resolution: TenantResolution, tenant: Uuid) -> Option<String> {
    (resolution == TenantResolution::Host && tenant != DEFAULT_TENANT_ID)
        .then(|| tenant.simple().to_string())
}

/// The prefix a storage key `key` (a URI without `local://`) is under: its
/// first segment when that is a site's id in simple form, which no other
/// writer ever makes the first segment (uploads start with the year, and an
/// import's record path is placed under its site's prefix).
pub fn prefix_of(key: &str) -> Option<&str> {
    let first = key.split('/').next()?;
    (first.len() == 32
        && first
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        && key.len() > first.len() + 1)
        .then_some(first)
}

/// `key` (a URI without `local://`) split into its site prefix and the rest:
/// `("", key)` for a key under no prefix.
pub fn split_prefix(key: &str) -> (&str, &str) {
    match prefix_of(key) {
        Some(prefix) => (prefix, &key[prefix.len() + 1..]),
        None => ("", key),
    }
}

/// The address a file whose storage key is `key` would be served at by key:
/// `/files/{key}`, the form `file_managed.public_path` holds.
pub fn public_path_of(key: &str) -> String {
    crate::file::address::stored_public_path(key)
}

/// Whether `path` is a public path this kernel would store: `/files/`
/// followed by a path the `/files/` route answers on a `host` mode install
/// (`routes::file::is_requested_original`), so an address a file is
/// given is always one a request reaches: no `..`, empty or `.` segment,
/// backslash or NUL, no derivative tree (`styles/`, `{site}/styles/`), no
/// `data-export/` or site static tree, and no working file name.
pub fn is_public_path(path: &str) -> bool {
    crate::file::address::name_of_public_path(path)
        .is_some_and(|rest| crate::routes::file::is_requested_original(rest, true))
}

/// The storage URI `uri` (a `local://` URI a config export carried) placed
/// under `tenant`'s prefix, as a config import keeps it: the part after the
/// URI's own site prefix, if it had one, under `{tenant}/` for a site and
/// under no prefix for the network (the same rule an upload's URI follows).
/// `None` for a URI this kernel would not write: not `local://`, a segment
/// empty, `.` or `..`, a backslash or NUL, or a key in a site's own
/// derivative or static file tree.
pub fn rebase_key(uri: &str, tenant: Option<Uuid>) -> Option<String> {
    let key = crate::file::address::key_of(uri)?;
    if !crate::file::address::is_valid_key(key) {
        return None;
    }
    let (_, rest) = split_prefix(key);
    let first = rest.split('/').next().unwrap_or_default();
    if first.eq_ignore_ascii_case("styles")
        || first.eq_ignore_ascii_case(crate::file::site_static::OBJECT_DIR)
    {
        return None;
    }
    Some(match tenant.filter(|t| *t != DEFAULT_TENANT_ID) {
        Some(site) => crate::file::address::uri_of(&format!("{}/{rest}", site.simple())),
        None => crate::file::address::uri_of(rest),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_site_on_a_host_mode_install_has_a_prefix() {
        let site = Uuid::now_v7();
        assert_eq!(
            site_prefix(TenantResolution::Host, site),
            Some(site.simple().to_string())
        );
        assert_eq!(site_prefix(TenantResolution::Host, DEFAULT_TENANT_ID), None);
        assert_eq!(site_prefix(TenantResolution::Default, site), None);
        assert_eq!(site_prefix(TenantResolution::Header, site), None);
    }

    #[test]
    fn a_key_is_split_at_a_site_prefix_only() {
        let site = Uuid::now_v7().simple().to_string();
        let key = format!("{site}/kt/logo.png");
        assert_eq!(split_prefix(&key), (site.as_str(), "kt/logo.png"));
        assert_eq!(split_prefix("2026/12/x.png"), ("", "2026/12/x.png"));
        assert_eq!(split_prefix("kt/logo.png"), ("", "kt/logo.png"));
        // A bare id is a file named like one, not a prefix.
        assert_eq!(split_prefix(&site), ("", site.as_str()));
        let upper = site.to_ascii_uppercase();
        assert_eq!(prefix_of(&format!("{upper}/x")), None);
    }

    #[test]
    fn a_kept_uri_moves_to_the_target_sites_prefix() {
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let from_a = format!("local://{}/kt/logo.png", a.simple());
        assert_eq!(
            rebase_key(&from_a, Some(b)),
            Some(format!("local://{}/kt/logo.png", b.simple()))
        );
        assert_eq!(rebase_key(&from_a, Some(a)), Some(from_a.clone()));
        assert_eq!(
            rebase_key(&from_a, None),
            Some("local://kt/logo.png".to_string())
        );
        assert_eq!(
            rebase_key("local://2026/12/x.png", Some(DEFAULT_TENANT_ID)),
            Some("local://2026/12/x.png".to_string())
        );
        assert_eq!(
            rebase_key("local://2026/12/x.png", Some(b)),
            Some(format!("local://{}/2026/12/x.png", b.simple()))
        );
        for bad in [
            "s3://x/y".to_string(),
            "local://a/../b".to_string(),
            "local://a//b".to_string(),
            "local://styles/w400/x.png".to_string(),
            format!("local://{}/styles/w400/x.png", a.simple()),
            format!("local://{}/site-static/x", a.simple()),
        ] {
            assert_eq!(rebase_key(&bad, Some(b)), None, "{bad}");
        }
    }

    #[test]
    fn a_public_path_is_a_files_address() {
        assert!(is_public_path("/files/kt/logo.png"));
        for bad in [
            "kt/logo.png",
            "/files/",
            "/files/../x",
            "/files/a//b",
            "/files/a/./b",
            "/static/x",
            "/files/a\\b",
            "/files/styles/w400.v1/x.png",
            "/files/STYLES/x.png",
            "/files/data-export/x.zip",
            "/files/a/.trovato-tmp-0197abc",
            "/files/a/../x.png",
        ] {
            assert!(!is_public_path(bad), "{bad}");
        }
        // Two dots inside a segment are an ordinary name (BG83a).
        assert!(is_public_path("/files/a..b/x.png"));
        let site = Uuid::now_v7().simple().to_string();
        assert!(!is_public_path(&format!(
            "/files/{site}/styles/w400.v1/x.png"
        )));
        assert!(is_public_path(&format!("/files/{site}/2026/12/x.png")));
        assert_eq!(public_path_of("kt/logo.png"), "/files/kt/logo.png");
    }
}
