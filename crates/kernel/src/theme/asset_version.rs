//! The version each stylesheet and script address carries (`?v=…`), so a
//! browser that holds an older file asks again (`docs/design/themes.md`,
//! "Asset versioning").
//!
//! The install's own static files (`STATIC_DIR`) share one version, a hash of
//! all of them. A theme's or a plugin's file carries its own content hash:
//! it can change while the install's files do not, and the other way round.
//! Both are computed once, when the server starts.

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use sha2::{Digest, Sha256};

/// The characters of a hash a version keeps (64 bits).
const LENGTH: usize = 16;

/// The versions shared by an engine and the Tera functions it registers.
pub(super) type SharedVersions = Arc<parking_lot::RwLock<AssetVersions>>;

/// The version of every address this server writes.
#[derive(Debug, Clone)]
pub struct AssetVersions {
    /// The install's static files, all together: what `asset_version()`
    /// returns.
    install: String,
    /// Each theme and plugin file's own version, by its address
    /// (`/static/themes/<name>/…`, `/static/plugins/<name>/…`).
    own: HashMap<String, String>,
}

impl Default for AssetVersions {
    /// An engine that serves no static files (a unit test's): the kernel's
    /// version stands in.
    fn default() -> Self {
        Self {
            install: crate::update_status::running_version().to_string(),
            own: HashMap::new(),
        }
    }
}

impl AssetVersions {
    /// The versions of the static files in `static_dirs`, leaving out what is
    /// inside `skip` (the search index, which changes while the server runs).
    ///
    /// The same files give the same version on every server: each path with
    /// its content hash, in path order, a later directory's file replacing an
    /// earlier one's as it does when served.
    pub fn of_install(static_dirs: &[PathBuf], skip: &[PathBuf]) -> Self {
        let files: BTreeMap<String, String> =
            crate::routes::static_files::content_hashes_except(static_dirs, skip)
                .into_iter()
                .collect();
        let mut hash = Sha256::new();
        for (path, content) in &files {
            hash.update(path.as_bytes());
            hash.update([0]);
            hash.update(content.as_bytes());
            hash.update(b"\n");
        }
        Self {
            install: short(&hex::encode(hash.finalize())).to_string(),
            own: HashMap::new(),
        }
    }

    /// Add the files served under `base` (`/static/plugins/<name>`), each
    /// with its content hash ([`crate::routes::static_files::content_hashes`]).
    pub fn add_own(&mut self, base: &str, hashes: &HashMap<String, String>) {
        self.own.extend(
            hashes
                .iter()
                .map(|(path, hash)| (format!("{base}/{path}"), short(hash).to_string())),
        );
    }

    /// The install's version.
    pub fn install(&self) -> &str {
        &self.install
    }

    /// `address` with its version. One that already has a query, is not under
    /// `/static/`, or names the search index or a plugin file the server did
    /// not find at start is returned as it is.
    ///
    /// A path under `/static/themes/` that is not the theme's own file is a
    /// stock file it falls back to, so it carries the install's version.
    pub fn address(&self, address: &str) -> String {
        let bare = address.contains('?')
            || !address.starts_with("/static/")
            || address.starts_with("/static/pagefind/");
        let version = match self.own.get(address) {
            _ if bare => None,
            Some(own) => Some(own.as_str()),
            None if address.starts_with("/static/plugins/") => None,
            None => Some(self.install.as_str()),
        };
        match version {
            Some(version) => format!("{address}?v={version}"),
            None => address.to_string(),
        }
    }
}

/// The part of a content hash (hex) a version keeps.
pub(crate) fn short(hash: &str) -> &str {
    hash.get(..LENGTH).unwrap_or(hash)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn write(root: &std::path::Path, files: &[(&str, &str)]) {
        for (path, content) in files {
            let path = root.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, content).unwrap();
        }
    }

    #[test]
    fn the_install_version_is_the_served_content_and_nothing_else() {
        let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        write(one.path(), &[("css/a.css", "a"), ("js/b.js", "b")]);
        write(two.path(), &[("js/b.js", "b"), ("css/a.css", "a")]);
        let version = |dirs: &[PathBuf], skip: &[PathBuf]| {
            AssetVersions::of_install(dirs, skip).install().to_string()
        };
        let first = version(&[one.path().into()], &[]);
        assert_eq!(first.len(), LENGTH);
        assert_eq!(first, version(&[one.path().into()], &[]), "twice");
        assert_eq!(first, version(&[two.path().into()], &[]), "another server");

        // The index is left out, in a static root or wherever it is built.
        write(two.path(), &[("pagefind/pagefind.js", "index")]);
        assert_ne!(first, version(&[two.path().into()], &[]));
        let index = two.path().join("pagefind");
        assert_eq!(
            first,
            version(&[two.path().into()], std::slice::from_ref(&index))
        );
        assert_eq!(
            first,
            version(&[two.path().into()], &[two.path().join("./js/../pagefind")]),
            "another spelling of the same directory"
        );

        // An overlay counts by the file that is served.
        let over = tempfile::tempdir().unwrap();
        write(over.path(), &[("css/a.css", "a")]);
        let dirs = [one.path().to_path_buf(), over.path().to_path_buf()];
        assert_eq!(first, version(&dirs, &[]), "the same bytes laid over");
        write(over.path(), &[("css/a.css", "changed")]);
        assert_ne!(first, version(&dirs, &[]));

        // Moving a byte between a name and a content is a change.
        write(two.path(), &[("css/a.css", "b"), ("js/b.js", "a")]);
        assert_ne!(first, version(&[two.path().into()], &[index]));
    }

    #[test]
    fn an_address_carries_the_version_of_the_file_it_names() {
        let mut versions = AssetVersions {
            install: "install".to_string(),
            own: HashMap::new(),
        };
        let hashes = HashMap::from([("css/x.css".to_string(), "0123456789abcdef99".to_string())]);
        versions.add_own("/static/themes/x", &hashes);
        versions.add_own("/static/plugins/x", &hashes);
        for (address, expected) in [
            ("/static/css/base.css", "/static/css/base.css?v=install"),
            (
                "/static/themes/x/css/x.css",
                "/static/themes/x/css/x.css?v=0123456789abcdef",
            ),
            (
                "/static/themes/x/css/base.css",
                "/static/themes/x/css/base.css?v=install",
            ),
            (
                "/static/plugins/x/css/x.css",
                "/static/plugins/x/css/x.css?v=0123456789abcdef",
            ),
            (
                "/static/plugins/x/css/gone.css",
                "/static/plugins/x/css/gone.css",
            ),
            ("/static/css/base.css?v=1", "/static/css/base.css?v=1"),
            (
                "/static/pagefind/pagefind.js",
                "/static/pagefind/pagefind.js",
            ),
            ("https://cdn.example/x.js", "https://cdn.example/x.js"),
        ] {
            assert_eq!(versions.address(address), expected);
        }
    }
}
