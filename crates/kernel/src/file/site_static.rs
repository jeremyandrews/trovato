//! A site's own static files (BG85h).
//!
//! `STATIC_DIR` is one tree for the whole install, so what one site's content
//! links to cannot live there on a hosted network. A site's own files are
//! stored in the install's file store instead, under the site's prefix, and
//! `site_static_file` maps (site, path) to the stored object.
//! `/static/<path>` asks here after `STATIC_DIR` has no such file
//! (`routes::static_files`), so the install's file always wins.
//!
//! Only `trovato site static import` writes them ([`import`]): it makes the
//! site's files match a directory. Each stored version has a URI of its own, so
//! a request never reads one version's bytes under another's tag, and a removed
//! row's object is queued for removal by the table's trigger.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use bytes::Bytes;
use sha2::{Digest, Sha256};
use sqlx::{Connection, PgPool};
use tracing::warn;
use uuid::Uuid;

use super::FileStorage;

/// The file types a site can have, by extension, with the type each is served
/// as. Nothing here runs in a page: no HTML, script, stylesheet or font.
const TYPES: &[(&str, &str)] = &[
    ("svg", SVG),
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("avif", "image/avif"),
    ("ico", "image/x-icon"),
    ("pdf", "application/pdf"),
    ("md", "text/markdown; charset=utf-8"),
    ("txt", "text/plain; charset=utf-8"),
];

/// The one accepted type that can hold a script; the serving route sends it
/// with a policy that runs none.
pub const SVG: &str = "image/svg+xml";

/// Parts of `/static/` that belong to the install: the search index, and
/// themes' and plugins' files.
const RESERVED: &[&str] = &["pagefind", "themes", "plugins"];

/// The directory of a site's prefix that holds its static files.
pub(crate) const OBJECT_DIR: &str = "site-static";

/// One of a site's static files, as stored.
#[derive(Debug, Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct SiteStaticFile {
    /// Its path under `/static/`.
    pub path: String,
    /// The stored object.
    pub uri: String,
    /// The SHA-256 of its bytes, in hex.
    pub sha256: String,
    /// Its size in bytes.
    pub size: i64,
    /// When these bytes were stored.
    pub changed: chrono::DateTime<chrono::Utc>,
}

/// What an [`import`] did.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Files new or changed, or whose stored object was gone.
    pub stored: usize,
    /// Files the site had already, byte for byte.
    pub unchanged: usize,
    /// Files the directory no longer holds.
    pub removed: usize,
    /// Every path of the directory, sorted.
    pub paths: Vec<String>,
}

/// The type `path` is served as, or `None` for a type a site cannot have.
pub fn content_type(path: &str) -> Option<&'static str> {
    let (_, extension) = path.rsplit('/').next()?.rsplit_once('.')?;
    TYPES
        .iter()
        .find(|(known, _)| known.eq_ignore_ascii_case(extension))
        .map(|(_, mime)| *mime)
}

/// Why a site cannot have a file at `path`, or `None` when it can.
pub fn refusal(path: &str) -> Option<String> {
    let mut parts = path.split('/');
    if parts.clone().any(|part| part.is_empty()) {
        return Some("is not a relative path".to_string());
    }
    if parts.clone().any(|part| part.starts_with('.')) {
        return Some("is hidden".to_string());
    }
    if path.contains("..") || path.contains('\\') || path.chars().any(char::is_control) {
        return Some("has a character or `..` that no address can name".to_string());
    }
    if let Some(first) = parts.next()
        && RESERVED.iter().any(|name| name.eq_ignore_ascii_case(first))
    {
        return Some(format!("is under {first}/, which is the install's"));
    }
    if content_type(path).is_none() {
        let known: Vec<&str> = TYPES.iter().map(|(extension, _)| *extension).collect();
        return Some(format!("is not of an accepted type ({})", known.join(", ")));
    }
    None
}

/// Whether the storage key `path` is a site's static file. The upload routes
/// refuse it: it is served at its `/static/` address, on its own site, only.
pub fn is_object_key(path: &str) -> bool {
    let mut parts = path.split('/');
    parts
        .next()
        .is_some_and(|site| Uuid::try_parse(site).is_ok())
        && parts
            .next()
            .is_some_and(|dir| dir.eq_ignore_ascii_case(OBJECT_DIR))
}

/// A new object's URI, under `tenant`'s prefix.
fn new_object_uri(tenant: Uuid) -> String {
    let id = Uuid::now_v7().simple();
    format!("local://{}/{OBJECT_DIR}/{id}", tenant.simple())
}

/// `tenant`'s file at `path`: one query, or none for a path no site can have.
pub async fn find(pool: &PgPool, tenant: Uuid, path: &str) -> Result<Option<SiteStaticFile>> {
    if refusal(path).is_some() {
        return Ok(None);
    }
    sqlx::query_as(
        "SELECT path, uri, sha256, size, changed FROM site_static_file \
         WHERE tenant_id = $1 AND path = $2",
    )
    .bind(tenant)
    .bind(path)
    .fetch_optional(pool)
    .await
    .context("failed to look up a site's static file")
}

/// Every static file of `tenant`, by path.
pub async fn list(pool: &PgPool, tenant: Uuid) -> Result<Vec<SiteStaticFile>> {
    sqlx::query_as(
        "SELECT path, uri, sha256, size, changed FROM site_static_file \
         WHERE tenant_id = $1 ORDER BY path",
    )
    .bind(tenant)
    .fetch_all(pool)
    .await
    .context("failed to list a site's static files")
}

/// A file of the directory being imported.
#[derive(Debug)]
struct SourceFile {
    file: PathBuf,
    sha256: String,
    size: i64,
}

/// Every file under `dir` by its path relative to it. One that a site cannot
/// have refuses them all, naming each.
fn scan(dir: &Path) -> Result<BTreeMap<String, SourceFile>> {
    let root = std::fs::canonicalize(dir)
        .with_context(|| format!("cannot read the directory {}", dir.display()))?;
    if !root.is_dir() {
        bail!("{} is not a directory", dir.display());
    }
    let mut files = BTreeMap::new();
    let mut refused = Vec::new();
    scan_into(
        &root,
        &root,
        "",
        &mut vec![root.clone()],
        &mut files,
        &mut refused,
    )?;
    if !refused.is_empty() {
        refused.sort();
        bail!(
            "nothing was imported; {} of the files cannot be a site's:\n  {}",
            refused.len(),
            refused.join("\n  ")
        );
    }
    Ok(files)
}

/// Add what `dir` holds. `prefix` is its path relative to `root` as walked, and
/// `above` the real directories down to it, so a link back up is not followed.
fn scan_into(
    root: &Path,
    dir: &Path,
    prefix: &str,
    above: &mut Vec<PathBuf>,
    files: &mut BTreeMap<String, SourceFile>,
    refused: &mut Vec<String>,
) -> Result<()> {
    let entries =
        std::fs::read_dir(dir).with_context(|| format!("cannot read {}", dir.display()))?;
    for entry in entries {
        let entry = entry.with_context(|| format!("cannot read {}", dir.display()))?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            refused.push(format!("{prefix}{}: is not UTF-8", name.to_string_lossy()));
            continue;
        };
        let path = format!("{prefix}{name}");
        // Before anything is followed or read.
        if name.starts_with('.') {
            refused.push(format!("{path}: is hidden"));
            continue;
        }
        let Ok(real) = std::fs::canonicalize(entry.path()) else {
            refused.push(format!("{path}: is a link to nothing"));
            continue;
        };
        if !real.starts_with(root) {
            refused.push(format!("{path}: is a link out of the directory"));
            continue;
        }
        let kind =
            std::fs::metadata(&real).with_context(|| format!("cannot read {}", real.display()))?;
        if kind.is_dir() {
            if above.contains(&real) {
                refused.push(format!("{path}: is a link to a directory it is in"));
                continue;
            }
            above.push(real.clone());
            scan_into(root, &real, &format!("{path}/"), above, files, refused)?;
            above.pop();
        } else if !kind.is_file() {
            refused.push(format!("{path}: is not a file"));
        } else if let Some(reason) = refusal(&path) {
            refused.push(format!("{path}: {reason}"));
        } else {
            let bytes =
                std::fs::read(&real).with_context(|| format!("cannot read {}", real.display()))?;
            let source = SourceFile {
                file: real,
                sha256: hex::encode(Sha256::digest(&bytes)),
                size: i64::try_from(bytes.len()).context("a file is too large")?,
            };
            files.insert(path, source);
        }
    }
    Ok(())
}

/// Make `tenant`'s static files those of `dir`: new and changed files are
/// stored, as are files whose object the store has lost, the rest left alone,
/// and files `dir` does not hold removed. Every
/// file is checked before any is stored, and the site's rows change in one
/// transaction, so a failure leaves the site as it was.
pub async fn import(
    pool: &PgPool,
    storage: &dyn FileStorage,
    tenant: Uuid,
    dir: &Path,
) -> Result<ImportReport> {
    let source = scan(dir)?;

    // A connection of its own, closed on every way out of here, and the
    // site's lock with it: two imports of one site take turns.
    let mut db = pool.acquire().await?.detach();
    sqlx::query("SELECT pg_advisory_lock(hashtextextended('site_static:' || $1::text, 0))")
        .bind(tenant)
        .execute(&mut db)
        .await
        .context("failed to take the site's import lock")?;
    let held: Vec<(String, String, String)> =
        sqlx::query_as("SELECT path, uri, sha256 FROM site_static_file WHERE tenant_id = $1")
            .bind(tenant)
            .fetch_all(&mut db)
            .await
            .context("failed to read the site's static files")?;
    let held: HashMap<&str, (&str, &str)> = held
        .iter()
        .map(|(path, uri, sha256)| (path.as_str(), (uri.as_str(), sha256.as_str())))
        .collect();

    // A file is unchanged when its bytes are and the store still has them, so an
    // import repairs a site whose objects were lost.
    let mut unchanged: HashSet<&str> = HashSet::new();
    for (path, file) in &source {
        let Some((uri, sha256)) = held.get(path.as_str()) else {
            continue;
        };
        if *sha256 == file.sha256
            && storage
                .exists(uri)
                .await
                .with_context(|| format!("failed to look for the stored {path}"))?
        {
            unchanged.insert(path);
        }
    }

    let changed: Vec<(&String, &SourceFile, String)> = source
        .iter()
        .filter(|(path, _)| !unchanged.contains(path.as_str()))
        .map(|(path, file)| (path, file, new_object_uri(tenant)))
        .collect();
    let dropped: Vec<&str> = held
        .keys()
        .filter(|path| !source.contains_key(**path))
        .copied()
        .collect();
    let report = ImportReport {
        stored: changed.len(),
        unchanged: source.len() - changed.len(),
        removed: dropped.len(),
        paths: source.keys().cloned().collect(),
    };
    if changed.is_empty() && dropped.is_empty() {
        return Ok(report);
    }

    // Queued for removal a day from now until the rows that name them are
    // stored, so an import that stops half way leaves no object behind.
    let new_uris: Vec<&str> = changed.iter().map(|(_, _, uri)| uri.as_str()).collect();
    sqlx::query(
        "INSERT INTO pending_file_erasure (uri, next_attempt) \
         SELECT uri, now() + interval '1 day' FROM unnest($1::text[]) AS uri",
    )
    .bind(&new_uris)
    .execute(&mut db)
    .await
    .context("failed to reserve the new objects")?;
    for (path, file, uri) in &changed {
        let bytes = tokio::fs::read(&file.file)
            .await
            .with_context(|| format!("cannot read {}", file.file.display()))?;
        if hex::encode(Sha256::digest(&bytes)) != file.sha256 {
            bail!("{path} changed while it was being imported; nothing was changed on the site");
        }
        storage
            .write_bytes(uri, Bytes::from(bytes))
            .await
            .with_context(|| format!("failed to store {path}"))?;
    }

    let mut tx = db.begin().await?;
    for (path, file, uri) in &changed {
        sqlx::query(
            "INSERT INTO site_static_file (tenant_id, path, uri, sha256, size) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (tenant_id, path) DO UPDATE \
             SET uri = EXCLUDED.uri, sha256 = EXCLUDED.sha256, size = EXCLUDED.size, \
                 changed = now()",
        )
        .bind(tenant)
        .bind(path)
        .bind(uri)
        .bind(&file.sha256)
        .bind(file.size)
        .execute(&mut *tx)
        .await
        .with_context(|| format!("failed to record {path}"))?;
    }
    sqlx::query("DELETE FROM site_static_file WHERE tenant_id = $1 AND path = ANY($2)")
        .bind(tenant)
        .bind(&dropped)
        .execute(&mut *tx)
        .await
        .context("failed to remove the dropped files")?;
    sqlx::query("DELETE FROM pending_file_erasure WHERE uri = ANY($1)")
        .bind(&new_uris)
        .execute(&mut *tx)
        .await
        .context("failed to keep the new objects")?;
    tx.commit().await?;

    // The trigger queued the old objects; remove them now. One that cannot be
    // removed stays queued for cron.
    let retired = changed
        .iter()
        .map(|(path, _, _)| path.as_str())
        .chain(dropped.iter().copied())
        .filter_map(|path| held.get(path).map(|(uri, _)| *uri));
    let mut gone = Vec::new();
    for uri in retired {
        match storage.delete(uri).await {
            Ok(()) => gone.push(uri),
            Err(error) => warn!(%uri, %error, "a replaced static file is left for cron to remove"),
        }
    }
    sqlx::query("DELETE FROM pending_file_erasure WHERE uri = ANY($1)")
        .bind(&gone)
        .execute(&mut db)
        .await
        .context("failed to clear the removed objects")?;
    Ok(report)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_path_is_refused_for_its_place_its_name_or_its_type() {
        for path in ["a.svg", "art/icon.SVG", "docs/raw/install.md", "a b.png"] {
            assert_eq!(refusal(path), None, "{path}");
        }
        for path in [
            "",
            "/a.svg",
            "a//b.svg",
            "../a.svg",
            "a/../b.svg",
            "./a.svg",
            ".a.svg",
            "a/.b/c.svg",
            "a..b.svg",
            "a\\b.svg",
            "a\n.svg",
            "pagefind/a.txt",
            "Themes/x/a.svg",
            "plugins/a.svg",
            "a.html",
            "a.js",
            "a.css",
            "a.woff2",
            "a.svg.html",
            "svg",
        ] {
            assert!(refusal(path).is_some(), "{path:?}");
        }
    }

    #[test]
    fn a_stored_object_is_known_by_its_key() {
        let uri = new_object_uri(crate::models::tenant::DEFAULT_TENANT_ID);
        assert!(is_object_key(uri.strip_prefix("local://").unwrap()));
        assert!(!is_object_key("2026/12/a_site-static.png"));
        assert!(!is_object_key("notes/site-static/a.png"));
    }

    #[test]
    fn a_link_inside_the_directory_is_followed_and_one_back_up_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("a")).unwrap();
        std::fs::write(dir.path().join("a/one.txt"), "one").unwrap();
        std::os::unix::fs::symlink(dir.path().join("a"), dir.path().join("b")).unwrap();
        let files = scan(dir.path()).unwrap();
        assert_eq!(files.keys().collect::<Vec<_>>(), ["a/one.txt", "b/one.txt"]);

        std::os::unix::fs::symlink(dir.path(), dir.path().join("a/up")).unwrap();
        let error = scan(dir.path()).unwrap_err().to_string();
        assert!(error.contains("a/up"), "{error}");
    }

    #[test]
    fn every_refused_file_is_named() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["good.txt", "a.html", "b.js"] {
            std::fs::write(dir.path().join(name), "x").unwrap();
        }
        let error = scan(dir.path()).unwrap_err().to_string();
        assert!(
            error.contains("a.html") && error.contains("b.js"),
            "{error}"
        );
        assert!(!error.contains("good.txt"), "{error}");
        assert!(scan(&dir.path().join("absent")).is_err());
        assert!(scan(&dir.path().join("good.txt")).is_err());
    }
}
