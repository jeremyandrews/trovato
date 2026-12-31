//! Static file serving, and the per site stylesheet route
//! (`routes::theme_sheet`) and the provider event intake (`routes::inbound`),
//! mounted with it.

use crate::routes::routing::get;
use axum::{
    Router,
    body::Body,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, HeaderValue, Response, StatusCode, header},
};
use sha2::{Digest, Sha256};
use std::path::PathBuf;
use tokio::fs;
use tower_http::compression::{CompressionLayer, Predicate, predicate::SizeAbove};
use tracing::warn;

use crate::state::AppState;

/// Bodies of fewer bytes than this are not gzipped (tower-http compresses a
/// body of this size or more); gzip would only grow them.
const MIN_COMPRESS_SIZE: u16 = 32;

/// Create the static files router.
///
/// Gzip applies to this route only (not the dynamic pages or the API), and
/// only to the types in `is_compressible`. The handler makes the `ETag` weak
/// itself when the response may go out encoded.
pub fn router() -> Router<AppState> {
    let compression = CompressionLayer::new()
        .gzip(true)
        .no_br()
        .no_deflate()
        .no_zstd()
        .compress_when(SizeAbove::new(MIN_COMPRESS_SIZE).and(Compressible));
    Router::new()
        .route("/static/{*path}", get(serve_static))
        .layer(compression)
        .merge(super::theme_sheet::router())
        .merge(super::inbound::router())
}

/// Whether a `Content-Type` is worth gzipping: text, JavaScript, JSON and SVG.
/// Pagefind's index files (`application/octet-stream`) and its WASM
/// (`application/wasm`) are gzip inside already and fall outside this list.
fn is_compressible(content_type: &str) -> bool {
    let essence = content_type.split(';').next().unwrap_or("").trim();
    essence.starts_with("text/")
        || matches!(
            essence,
            "application/javascript" | "application/json" | "image/svg+xml"
        )
}

/// tower-http predicate over [`is_compressible`].
#[derive(Clone, Copy)]
struct Compressible;

impl Predicate for Compressible {
    fn should_compress<B>(&self, response: &Response<B>) -> bool
    where
        B: axum::body::HttpBody,
    {
        response
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(is_compressible)
    }
}

/// The strong validator of a file's bytes: a quoted SHA-256 prefix (128 bits).
fn etag_of(content: &[u8]) -> String {
    format!("\"{}\"", hex::encode(&Sha256::digest(content)[..16]))
}

/// Whether the request's `If-None-Match` (every such field, not only the
/// first) names `etag` (weak comparison, a lone `*` matches anything).
pub(crate) fn none_match(request: &HeaderMap, etag: &str) -> bool {
    request
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .any(|field| entity_tags(field).any(|tag| tag == "*" || opaque(tag) == opaque(etag)))
}

/// An entity tag without its weak marker.
fn opaque(tag: &str) -> &str {
    tag.strip_prefix("W/").unwrap_or(tag)
}

/// The comma separated entries of an `If-None-Match` field. A comma inside a
/// quoted opaque tag does not separate entries.
fn entity_tags(field: &str) -> impl Iterator<Item = &str> {
    let mut rest = field;
    std::iter::from_fn(move || {
        while !rest.is_empty() {
            let mut quoted = false;
            let end = rest
                .char_indices()
                .find(|&(_, c)| {
                    if c == '"' {
                        quoted = !quoted;
                    }
                    c == ',' && !quoted
                })
                .map_or(rest.len(), |(i, _)| i);
            let tag = rest[..end].trim();
            rest = rest.get(end + 1..).unwrap_or("");
            if !tag.is_empty() {
                return Some(tag);
            }
        }
        None
    })
}

/// An HTTP-date (`Sun, 06 Nov 1994 08:49:37 GMT`).
fn http_date(time: std::time::SystemTime) -> Option<String> {
    let secs = time.duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    chrono::DateTime::from_timestamp(i64::try_from(secs).ok()?, 0)
        .map(|dt| dt.format("%a, %d %b %Y %H:%M:%S GMT").to_string())
}

/// Serve a static file.
///
/// The search path comes from the application state, resolved once at startup
/// from `STATIC_DIR`. It used to be re-read and re-split from the environment on
/// every single request — which meant serving a file was the busiest environment
/// reader in the process, and that a test could only steer it by mutating a
/// process-global.
///
/// A path no directory has is looked up in the request's site's own files
/// ([`crate::file::site_static`]), so the install's file wins a path both have
/// and a request it answers asks the database nothing.
///
/// A stylesheet or script is kept for a day only when the address carries the
/// version the server holds now ([`asked_version`]): the install's or
/// the file's own. Without one, or with another (a page drawn by a newer or
/// older server during a rolling deploy), the browser checks its `ETag` on
/// each use.
async fn serve_static(
    State(state): State<AppState>,
    Path(path): Path<String>,
    RawQuery(query): RawQuery,
    request_headers: HeaderMap,
) -> Response<Body> {
    let path = path.trim_start_matches('/');

    let runtime = state.runtime();
    let mut cache_control = "public, max-age=86400"; // 1 day cache
    let in_the_index = pagefind_path(path).is_some();
    let found = if let Some(rest) = pagefind_path(path) {
        // In `host` tenancy mode there is no static index (hosted tenancy
        // part 6): one built before the switch would hold every site's
        // items, so nothing of it is served on any host.
        if crate::cron::static_index_off(runtime.tenant_resolution) {
            return not_found();
        }
        // While a plugin that guards fields is missing, an index from before may
        // hold what it hides, and no run has yet replaced it.
        if state.plugin_runtime().guard_missing_here() {
            return not_found();
        }
        // The index's content addressed files never change under their names,
        // so they are immutable for as long as a cache may keep them (one
        // day, as before: removed content must not outlive that).
        // The fixed-name ones (`pagefind.js`, the UI files, the WASM and
        // `pagefind-entry.json`) are revalidated on every use, so a browser
        // never pairs a cached runtime with an index from another release;
        // the `ETag` below makes that revalidation a 304.
        cache_control = if trovato_search_index::publish::is_content_addressed(rest) {
            "public, max-age=86400, immutable"
        } else {
            "no-cache"
        };
        // The Pagefind index is served from wherever it is built, and only
        // from there, so a server never mixes its files with a stale copy.
        resolve_static_file(std::slice::from_ref(&runtime.pagefind_output_dir), rest).await
    } else if let Some((theme, rest)) = theme_path(path) {
        // A theme's own files, from its `static/` directory (B108), falling
        // back along its `base` chain to the stock static files (themes
        // part (b)).
        match state.theme().theme_static_dirs(theme) {
            Some(chain) => {
                let dirs: Vec<std::path::PathBuf> =
                    runtime.static_dirs.iter().cloned().chain(chain).collect();
                resolve_static_file(&dirs, rest).await
            }
            None => None,
        }
    } else if let Some((plugin, rest)) = plugin_path(path) {
        // A plugin's own files (a page builder component's stylesheet, for
        // one), from its `static/` directory, while it is enabled.
        // On a site that does not run it, as if it were absent.
        match state
            .plugin_static_dir(plugin)
            .filter(|_| crate::plugin::site_plugins::active_here(plugin))
        {
            Some(dir) => resolve_static_file(std::slice::from_ref(dir), rest).await,
            None => None,
        }
    } else {
        let found = resolve_static_file(&runtime.static_dirs, path).await;
        if found.is_none() {
            return serve_site_file(&state, path, &request_headers).await;
        }
        found
    };
    let Some((file_path, content, modified)) = found else {
        return not_found();
    };
    // The same index reached by another spelling (`/static/./pagefind/...`,
    // or a theme's fallback onto the stock directory that holds it) is
    // refused too: in `host` mode nothing under the index directory is
    // served, whatever path found it.
    if crate::cron::static_index_off(runtime.tenant_resolution)
        && in_an_index_dir(&file_path, &index_dirs(runtime)).await
    {
        return not_found();
    }

    let content_type = mime_from_path(&file_path);
    let etag = etag_of(&content);
    if !in_the_index && matches!(content_type, "text/css" | "application/javascript") {
        let is_install_file = runtime
            .static_dirs
            .iter()
            .any(|dir| file_path.starts_with(dir));
        // The install's version stands for a file of the install only: a
        // theme's or a plugin's can change without it.
        let current = asked_version(query.as_deref()).is_some_and(|asked| {
            asked == crate::theme::asset_version::short(etag.trim_matches('"'))
                || (is_install_file && state.theme().is_asset_version(asked))
        });
        if !current {
            cache_control = "no-cache";
        }
    }

    let validators = Validators::new(
        content_type,
        etag,
        content.len(),
        modified.and_then(http_date),
        &request_headers,
    );
    if validators.not_modified {
        validators.respond(cache_control, None)
    } else {
        validators.respond(cache_control, Some(Body::from(content)))
    }
}

/// Serve `path` from the request's site's own static files: the site's on its
/// own addresses, the network's on the network's.
async fn serve_site_file(
    state: &AppState,
    path: &str,
    request_headers: &HeaderMap,
) -> Response<Body> {
    use crate::file::{is_not_found, site_static};

    let tenant = crate::tenant_scope::write_tenant();
    // Asked twice only when an import replaced the file between the lookup and
    // the read: the first object is gone and the row names another.
    for _ in 0..2 {
        let file = match site_static::find(state.db(), tenant, path).await {
            Ok(Some(file)) => file,
            Ok(None) => return not_found(),
            Err(error) => {
                warn!(%path, error = %format!("{error:#}"), "failed to look up a site's static file");
                return unavailable();
            }
        };
        let Some(content_type) = site_static::content_type(&file.path) else {
            return not_found();
        };
        let validators = Validators::new(
            content_type,
            // The tag `etag_of` gives the same bytes.
            format!("\"{}\"", file.sha256.get(..32).unwrap_or(&file.sha256)),
            usize::try_from(file.size).unwrap_or(usize::MAX),
            http_date(file.changed.into()),
            request_headers,
        );
        let body = if validators.not_modified {
            None
        } else {
            // Streamed: no size limit applies to an imported file.
            match state.files().storage().read_stream(&file.uri, None).await {
                Ok(content) => Some(content),
                Err(error) if is_not_found(&error) => continue,
                Err(error) => {
                    warn!(%path, error = %format!("{error:#}"), "failed to read a site's static file");
                    return unavailable();
                }
            }
        };
        let length = body.as_ref().map(|content| content.total);
        let mut response = validators.respond(
            "public, max-age=86400",
            body.map(|content| Body::from_stream(content.stream)),
        );
        // A stream does not know its length, and compression decides by it.
        if let Some(length) = length {
            response
                .headers_mut()
                .insert(header::CONTENT_LENGTH, HeaderValue::from(length));
        }
        response.headers_mut().insert(
            header::X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        );
        if content_type == site_static::SVG {
            response
                .extensions_mut()
                .insert(crate::middleware::security_headers::StoredDocument);
        }
        return response;
    }
    warn!(%path, site = %tenant, "a site's static file is recorded but not stored");
    not_found()
}

/// The caching headers of one static file, and whether the request already
/// holds it.
struct Validators {
    content_type: &'static str,
    etag: String,
    last_modified: Option<String>,
    not_modified: bool,
}

impl Validators {
    /// `strong` names the file's bytes. A body that may go out gzipped is not
    /// those bytes, so its tag is weak, and the 200 and the 304 agree on it.
    fn new(
        content_type: &'static str,
        strong: String,
        size: usize,
        last_modified: Option<String>,
        request_headers: &HeaderMap,
    ) -> Self {
        let may_encode = is_compressible(content_type)
            && size >= usize::from(MIN_COMPRESS_SIZE)
            && request_headers
                .get_all(header::ACCEPT_ENCODING)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .any(|v| v.to_ascii_lowercase().contains("gzip"));
        let etag = if may_encode {
            format!("W/{strong}")
        } else {
            strong
        };
        Self {
            content_type,
            not_modified: none_match(request_headers, &etag),
            etag,
            last_modified,
        }
    }

    /// The 200 with `body`, or the 304 with none.
    fn respond(self, cache_control: &str, body: Option<Body>) -> Response<Body> {
        let mut builder = Response::builder()
            .header(header::CONTENT_TYPE, self.content_type)
            .header(header::CACHE_CONTROL, cache_control)
            .header(header::ETAG, self.etag);
        if let Some(date) = self.last_modified {
            builder = builder.header(header::LAST_MODIFIED, date);
        }
        // The body depends on `Accept-Encoding` for the types gzip applies to,
        // the 304 included, so a shared cache keeps the variants apart.
        if is_compressible(self.content_type) {
            builder = builder.header(header::VARY, "Accept-Encoding");
        }
        let (status, body) = match body {
            Some(body) => (StatusCode::OK, body),
            None => (StatusCode::NOT_MODIFIED, Body::empty()),
        };
        // Infallible: Response::builder() with hard-coded valid status and headers cannot fail
        #[allow(clippy::unwrap_used)]
        builder.status(status).body(body).unwrap()
    }
}

/// The version a request asks for (`?v=…`), as pages write it.
fn asked_version(query: Option<&str>) -> Option<&str> {
    query?.split('&').find_map(|pair| pair.strip_prefix("v="))
}

/// The part of a `/static/` path inside the Pagefind index, if it is one.
fn pagefind_path(path: &str) -> Option<&str> {
    path.strip_prefix("pagefind/")
}

/// The theme name and the path inside its `static/` directory, if `path` is
/// under `themes/<name>/`.
fn theme_path(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("themes/")?;
    let (theme, file) = rest.split_once('/')?;
    (!theme.is_empty() && !file.is_empty()).then_some((theme, file))
}

/// The plugin name and the path inside its `static/` directory, if `path` is
/// under `plugins/<name>/`.
fn plugin_path(path: &str) -> Option<(&str, &str)> {
    let rest = path.strip_prefix("plugins/")?;
    let (plugin, file) = rest.split_once('/')?;
    (!plugin.is_empty() && !file.is_empty()).then_some((plugin, file))
}

/// Every directory a static index may be in: `PAGEFIND_OUTPUT_DIR`, and the
/// default spot (`pagefind/`) under each static root, where a bundle built
/// before `PAGEFIND_OUTPUT_DIR` moved may still be.
pub(crate) fn index_dirs(runtime: &crate::config::RuntimeConfig) -> Vec<PathBuf> {
    std::iter::once(runtime.pagefind_output_dir.clone())
        .chain(runtime.static_dirs.iter().map(|dir| dir.join("pagefind")))
        .collect()
}

/// Whether `file` is inside any of `dirs` (see [`is_inside`]).
async fn in_an_index_dir(file: &std::path::Path, dirs: &[PathBuf]) -> bool {
    for dir in dirs {
        if is_inside(file, dir).await {
            return true;
        }
    }
    false
}

/// Whether `file` is inside `dir`, comparing their canonical paths (so `.`
/// segments and symbolic links cannot hide it). A `file` that cannot be
/// resolved counts as inside, so the caller refuses it; a `dir` that does
/// not exist holds nothing.
async fn is_inside(file: &std::path::Path, dir: &std::path::Path) -> bool {
    match (fs::canonicalize(file).await, fs::canonicalize(dir).await) {
        (Ok(file), Ok(dir)) => file.starts_with(dir),
        (Ok(_), Err(_)) => false,
        (Err(_), _) => true,
    }
}

/// Find the highest-precedence readable file for `path` across the search path.
///
/// Directories are searched from the end, so a later directory wins a
/// collision and an application asset overrides a kernel asset of the same
/// name. This matches the direction the theme engine overlays templates in.
///
/// The path-traversal guard runs once on the request path, before any root is
/// joined, so it holds for every root by construction: no ordering of the
/// search path can produce an escape that a single directory would have
/// rejected.
///
/// The modification time comes from the same open file as the bytes, so a file
/// replaced meanwhile cannot pair old bytes with a new time.
async fn resolve_static_file(
    dirs: &[PathBuf],
    path: &str,
) -> Option<(PathBuf, Vec<u8>, Option<std::time::SystemTime>)> {
    // Security: prevent path traversal
    if path.contains("..") || path.contains('\0') {
        return None;
    }

    for dir in dirs.iter().rev() {
        let file_path = dir.join(path);
        match read_with_mtime(&file_path).await {
            Ok((content, modified)) => return Some((file_path, content, modified)),
            Err(e) => {
                if e.kind() != std::io::ErrorKind::NotFound {
                    warn!(path = %file_path.display(), error = %e, "failed to read static file");
                }
            }
        }
    }

    None
}

/// A file's bytes and modification time, both from one open handle.
async fn read_with_mtime(
    path: &std::path::Path,
) -> std::io::Result<(Vec<u8>, Option<std::time::SystemTime>)> {
    use tokio::io::AsyncReadExt;
    let mut file = fs::File::open(path).await?;
    let modified = file.metadata().await.ok().and_then(|m| m.modified().ok());
    let mut content = Vec::new();
    file.read_to_end(&mut content).await?;
    Ok((content, modified))
}

/// The database or the file store did not answer: not a 404, which would say
/// the file is not there.
fn unavailable() -> Response<Body> {
    let mut response = Response::new(Body::from("Not available"));
    *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn not_found() -> Response<Body> {
    // Infallible: Response::builder() with hard-coded valid status cannot fail
    #[allow(clippy::unwrap_used)]
    Response::builder()
        .status(StatusCode::NOT_FOUND)
        .body(Body::from("Not found"))
        .unwrap()
}

/// The SHA-256 (64 hex characters) of every file on a static search path,
/// by its path relative to its directory.
///
/// Every directory is scanned in order and a later directory replaces an
/// earlier entry of the same relative path, which is the precedence
/// `resolve_static_file` serves with. Both ends have to agree: a hash of a
/// shadowed file would version a URL by bytes nobody is ever served.
/// `theme_asset()` versions a theme's files with this (`?v=<hash>`, themes
/// part (c)); [`build_asset_manifest`] names hashed copies with it.
pub fn content_hashes(dirs: &[PathBuf]) -> std::collections::HashMap<String, String> {
    content_hashes_except(dirs, &[])
}

/// [`content_hashes`], leaving out the search indexes `indexes`, however
/// either path spells them, and the directories beside them that an index is
/// built in before it is published.
pub fn content_hashes_except(
    dirs: &[PathBuf],
    indexes: &[PathBuf],
) -> std::collections::HashMap<String, String> {
    let skip: Vec<SkippedIndex> = indexes.iter().map(|dir| SkippedIndex::of(dir)).collect();
    let mut hashes = std::collections::HashMap::new();
    for dir in dirs {
        // A missing directory yields nothing rather than an error, so an
        // optional app overlay directory is not a startup failure.
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            scan_dir_recursive(dir, &entry.path(), &skip, &mut hashes);
        }
    }
    hashes
}

/// A search index a scan leaves out.
struct SkippedIndex {
    /// Where it is, symbolic links followed; `None` while it does not exist.
    target: Option<PathBuf>,
    /// The directory that holds it, which exists before a first index does.
    parent: Option<PathBuf>,
    /// What a directory its next version is built in starts with
    /// ([`trovato_search_index::publish::staging_dir_for`]).
    staging: String,
}

impl SkippedIndex {
    fn of(index: &std::path::Path) -> Self {
        let parent = match index.parent() {
            Some(parent) if !parent.as_os_str().is_empty() => parent,
            _ => std::path::Path::new("."),
        };
        Self {
            target: std::fs::canonicalize(index).ok(),
            parent: std::fs::canonicalize(parent).ok(),
            staging: trovato_search_index::publish::staging_prefix(index),
        }
    }

    /// Whether `dir`, a canonical path, is the index or one being built.
    fn holds(&self, dir: &std::path::Path) -> bool {
        self.target.as_deref() == Some(dir)
            || (dir
                .parent()
                .is_some_and(|p| self.parent.as_deref() == Some(p))
                && dir
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with(&self.staging)))
    }
}

/// The SHA-256 of a file's content, read in pieces so that a large file is
/// never held whole in memory.
fn hash_of_file(path: &std::path::Path) -> std::io::Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;

    let mut file = std::fs::File::open(path)?;
    let mut hash = Sha256::new();
    let mut piece = vec![0_u8; 64 * 1024];
    loop {
        match file.read(&mut piece) {
            Ok(0) => return Ok(hex::encode(hash.finalize())),
            Ok(n) => hash.update(&piece[..n]),
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
}

/// Build an asset manifest mapping original paths to content-hashed paths.
///
/// Hashes the given static search path with [`content_hashes`] and creates
/// a mapping like `css/theme.css` → `css/theme.a1b2c3d4.css`. The short hash
/// (first 8 hex chars) is inserted before the extension.
///
/// Takes the search path rather than reading `STATIC_DIR`: there used to be a
/// no-argument wrapper that did, and it was the only other environment reader in
/// this module.
pub fn build_asset_manifest(dirs: &[PathBuf]) -> std::collections::HashMap<String, String> {
    content_hashes(dirs)
        .into_iter()
        .map(|(relative, hash)| {
            let short_hash = &hash[..8];
            // "css/theme.css" → "css/theme.a1b2c3d4.css"
            let hashed = match std::path::Path::new(&relative)
                .extension()
                .and_then(|e| e.to_str())
            {
                Some(ext) => {
                    let stem = relative
                        .strip_suffix(&format!(".{ext}"))
                        .unwrap_or(&relative);
                    format!("{stem}.{short_hash}.{ext}")
                }
                None => format!("{relative}.{short_hash}"),
            };
            (relative, hashed)
        })
        .collect()
}

fn scan_dir_recursive(
    base: &std::path::Path,
    path: &std::path::Path,
    skip: &[SkippedIndex],
    hashes: &mut std::collections::HashMap<String, String>,
) {
    if path.is_dir() {
        if !skip.is_empty()
            && std::fs::canonicalize(path).is_ok_and(|dir| skip.iter().any(|s| s.holds(&dir)))
        {
            return;
        }
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten() {
                scan_dir_recursive(base, &entry.path(), skip, hashes);
            }
        }
        return;
    }

    let Ok(relative) = path.strip_prefix(base) else {
        return;
    };
    let Ok(hash) = hash_of_file(path) else {
        return;
    };
    let relative = relative
        .components()
        .map(|c| c.as_os_str().to_string_lossy())
        .collect::<Vec<_>>()
        .join("/");
    hashes.insert(relative, hash);
}

/// Register the `asset_url` Tera function using the manifest.
///
/// Usage in templates: `{{ asset_url(path="css/theme.css") }}`
/// Returns `/static/css/theme.a1b2c3d4.css` if hashed, or `/static/css/theme.css` as fallback.
pub fn register_asset_url_function(
    tera: &mut tera::Tera,
    manifest: std::collections::HashMap<String, String>,
) {
    let manifest = std::sync::Arc::new(manifest);
    tera.register_function(
        "asset_url",
        move |args: &std::collections::HashMap<String, tera::Value>| {
            let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let resolved = manifest.get(path).map(|s| s.as_str()).unwrap_or(path);
            Ok(tera::Value::String(format!("/static/{resolved}")))
        },
    );
}

fn mime_from_path(path: &std::path::Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()) {
        Some("js") => "application/javascript",
        Some("css") => "text/css",
        Some("html") => "text/html",
        Some("json") => "application/json",
        // Text a browser should display rather than download: `llms.txt`, a
        // served markdown file, a static sitemap or feed. The charset is explicit
        // because without one a browser may decode UTF-8 text as Latin-1.
        Some("md") => "text/markdown; charset=utf-8",
        Some("txt") => "text/plain; charset=utf-8",
        Some("xml") => "application/xml; charset=utf-8",
        Some("png") => "image/png",
        Some("jpg") | Some("jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("svg") => "image/svg+xml",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("ico") => "image/x-icon",
        Some("wasm") => "application/wasm",
        Some("pdf") => "application/pdf",
        // A web app manifest is only honoured under this type; served as
        // `application/octet-stream` a browser ignores the whole manifest.
        Some("webmanifest") => "application/manifest+json",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// Build a throwaway static root and return its path.
    fn scratch_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "trovato_static_{}_{}_{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create scratch static root");
        dir
    }

    fn write_asset(root: &std::path::Path, rel: &str, body: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create asset subdir");
        }
        std::fs::write(path, body).expect("write asset");
    }

    /// The index directory guard (hosted tenancy part 6): a file of the
    /// static root that is the index, found by the generic branch under any
    /// spelling, is inside it; a file beside it is not.
    #[tokio::test]
    async fn a_file_of_the_index_is_inside_it_under_any_spelling() {
        let root = scratch_root("pagefind_guard");
        write_asset(&root, "pagefind/pagefind-entry.json", "{}");
        write_asset(&root, "css/site.css", "body{}");
        let index = root.join("pagefind");
        let (found, _, _) = resolve_static_file(
            std::slice::from_ref(&root),
            "./pagefind/pagefind-entry.json",
        )
        .await
        .expect("the generic branch reads it");
        assert!(is_inside(&found, &index).await);
        assert!(is_inside(&root.join("pagefind/pagefind-entry.json"), &index).await);
        assert!(!is_inside(&root.join("css/site.css"), &index).await);
        // A bundle left in a static root's `pagefind/` after the index moved
        // elsewhere is still an index directory.
        let moved = root.join("elsewhere");
        assert!(
            in_an_index_dir(&found, &[moved.clone(), root.join("pagefind")]).await,
            "the stale bundle beside a moved index"
        );
        assert!(!in_an_index_dir(&root.join("css/site.css"), &[moved, index.clone()]).await);
        // An index directory that does not exist holds nothing.
        assert!(!is_inside(&root.join("css/site.css"), &root.join("absent")).await);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn short_hash(body: &str) -> String {
        use sha2::{Digest, Sha256};
        let mut hasher = Sha256::new();
        hasher.update(body.as_bytes());
        hex::encode(hasher.finalize())[..8].to_string()
    }

    /// An asset that exists only in the overlay is served, which is the whole
    /// point: an application ships a stylesheet from its own repository
    /// without adding a file to the kernel tree.
    #[tokio::test]
    async fn overlay_only_asset_is_served() {
        let kernel = scratch_root("kernel_only");
        let app = scratch_root("app_only");
        write_asset(&app, "css/app.css", "APP");

        let dirs = vec![kernel.clone(), app.clone()];
        let (path, content, _) = resolve_static_file(&dirs, "css/app.css")
            .await
            .expect("an asset present only in the overlay must be served");
        assert_eq!(content, b"APP");
        assert!(path.starts_with(&app));

        std::fs::remove_dir_all(&kernel).ok();
        std::fs::remove_dir_all(&app).ok();
    }

    /// A later directory wins a collision, the same direction the theme engine
    /// overlays templates in, so an app can restyle a kernel asset in place.
    #[tokio::test]
    async fn later_directory_wins_a_collision() {
        let kernel = scratch_root("kernel_collide");
        let app = scratch_root("app_collide");
        write_asset(&kernel, "css/theme.css", "KERNEL");
        write_asset(&app, "css/theme.css", "APP");

        let dirs = vec![kernel.clone(), app.clone()];
        let (_, content, _) = resolve_static_file(&dirs, "css/theme.css")
            .await
            .expect("the asset resolves");
        assert_eq!(content, b"APP", "the later root must win");

        std::fs::remove_dir_all(&kernel).ok();
        std::fs::remove_dir_all(&app).ok();
    }

    /// The manifest hash has to be the hash of the bytes actually served. If
    /// the two ends disagreed, `asset_url` would emit a cache-busting URL keyed
    /// to a shadowed file, and a changed overlay asset would keep its old URL.
    #[tokio::test]
    async fn manifest_hash_tracks_the_asset_actually_served() {
        let kernel = scratch_root("kernel_manifest");
        let app = scratch_root("app_manifest");
        write_asset(&kernel, "css/theme.css", "KERNEL");
        write_asset(&app, "css/theme.css", "APP");

        let dirs = vec![kernel.clone(), app.clone()];
        let manifest = build_asset_manifest(&dirs);
        assert_eq!(
            manifest.get("css/theme.css"),
            Some(&format!("css/theme.{}.css", short_hash("APP"))),
            "the manifest must hash the overlay copy, not the shadowed base one"
        );
        assert_ne!(short_hash("APP"), short_hash("KERNEL"));

        // And the served bytes are the ones that hash was taken over.
        let (_, content, _) = resolve_static_file(&dirs, "css/theme.css")
            .await
            .expect("the asset resolves");
        assert_eq!(content, b"APP");

        std::fs::remove_dir_all(&kernel).ok();
        std::fs::remove_dir_all(&app).ok();
    }

    /// A one-element search path behaves exactly as the single-directory
    /// `STATIC_DIR` did, both for serving and for the manifest.
    #[tokio::test]
    async fn single_directory_is_unchanged() {
        let only = scratch_root("single");
        write_asset(&only, "css/theme.css", "ONLY");
        write_asset(&only, "js/app.js", "JS");

        let dirs = vec![only.clone()];
        let (_, content, _) = resolve_static_file(&dirs, "css/theme.css")
            .await
            .expect("the asset resolves");
        assert_eq!(content, b"ONLY");
        assert!(resolve_static_file(&dirs, "css/absent.css").await.is_none());

        let manifest = build_asset_manifest(&dirs);
        assert_eq!(
            manifest.get("css/theme.css"),
            Some(&format!("css/theme.{}.css", short_hash("ONLY")))
        );
        assert_eq!(
            manifest.get("js/app.js"),
            Some(&format!("js/app.{}.js", short_hash("JS")))
        );
        assert_eq!(manifest.len(), 2);

        std::fs::remove_dir_all(&only).ok();
    }

    /// Path traversal stays blocked whatever the search path looks like. The
    /// guard runs before any root is joined, so adding roots cannot open an
    /// escape: the target below is reachable from either root by `..`.
    #[tokio::test]
    async fn traversal_is_blocked_on_every_root() {
        let parent = scratch_root("traversal");
        let kernel = parent.join("kernel");
        let app = parent.join("app");
        std::fs::create_dir_all(&kernel).expect("create kernel root");
        std::fs::create_dir_all(&app).expect("create app root");
        write_asset(&parent, "secret.txt", "SECRET");

        // Without the guard, this path resolves to a real file under both roots.
        assert!(kernel.join("../secret.txt").exists());
        assert!(app.join("../secret.txt").exists());

        for dirs in [
            vec![kernel.clone(), app.clone()],
            vec![app.clone(), kernel.clone()],
            vec![kernel.clone()],
        ] {
            assert!(
                resolve_static_file(&dirs, "../secret.txt").await.is_none(),
                "traversal must be refused for every search path"
            );
            assert!(
                resolve_static_file(&dirs, "css/../../secret.txt")
                    .await
                    .is_none()
            );
        }
        assert!(
            resolve_static_file(std::slice::from_ref(&kernel), "css/theme\0.css")
                .await
                .is_none()
        );

        std::fs::remove_dir_all(&parent).ok();
    }

    /// A missing directory in the search path is skipped, not fatal, so an
    /// optional overlay that a deployment does not use costs nothing.
    #[tokio::test]
    async fn missing_directory_is_tolerated() {
        let kernel = scratch_root("kernel_missing");
        write_asset(&kernel, "css/theme.css", "KERNEL");
        let scratch = tempfile::tempdir().expect("a scratch directory");
        let absent = scratch.path().join("definitely_absent");

        let dirs = vec![kernel.clone(), absent];
        let (_, content, _) = resolve_static_file(&dirs, "css/theme.css")
            .await
            .expect("a missing overlay must not hide the base asset");
        assert_eq!(content, b"KERNEL");
        assert_eq!(build_asset_manifest(&dirs).len(), 1);

        std::fs::remove_dir_all(&kernel).ok();
    }

    /// Under `X-Content-Type-Options: nosniff`, `application/octet-stream` makes
    /// a browser download a file rather than display or use it. These eight
    /// extensions all fell through to it; BL-09 named all eight and the first
    /// three were fixed on their own, which is why the rest are pinned here
    /// beside them rather than in a second test.
    #[test]
    fn every_extension_bl_09_named_has_a_type_a_browser_acts_on() {
        for (path, expected) in [
            ("docs/guide.md", "text/markdown; charset=utf-8"),
            ("llms.txt", "text/plain; charset=utf-8"),
            ("sitemap.xml", "application/xml; charset=utf-8"),
            ("hero.webp", "image/webp"),
            ("hero.avif", "image/avif"),
            ("terms.pdf", "application/pdf"),
            ("site.webmanifest", "application/manifest+json"),
            ("body.otf", "font/otf"),
        ] {
            assert_eq!(
                mime_from_path(std::path::Path::new(path)),
                expected,
                "{path} must be served as {expected}"
            );
        }
    }

    #[test]
    fn an_unknown_extension_is_still_octet_stream() {
        assert_eq!(
            mime_from_path(std::path::Path::new("archive.bin")),
            "application/octet-stream"
        );
    }

    // There is deliberately no `STATIC_DIR` test left in this module. It used to
    // hold the last environment-mutating test in the workspace, covering the
    // wiring of `static_dirs()` — the variable name, the split, the default.
    // `static_dirs()` is gone: the search path is a `Config` field now, so that
    // wiring lives in `config::config_tests` and is asserted from an explicit
    // settings map with nothing global involved. What is left here takes its
    // directories as arguments and needs no environment at all.

    #[test]
    fn a_quoted_comma_does_not_split_an_entity_tag() {
        let tags: Vec<_> = entity_tags(" \"a,*,b\" , W/\"c\",").collect();
        assert_eq!(tags, vec!["\"a,*,b\"", "W/\"c\""]);
    }

    #[test]
    fn plugin_paths_split_into_plugin_and_file() {
        assert_eq!(
            plugin_path("plugins/site/css/promo.css"),
            Some(("site", "css/promo.css"))
        );
        assert_eq!(plugin_path("plugins/site/"), None);
        assert_eq!(plugin_path("plugins/"), None);
        assert_eq!(plugin_path("css/theme.css"), None);
    }
}
