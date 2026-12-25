//! File storage backends.
//!
//! Provides the [`FileStorage`] trait and its two backends:
//! [`LocalFileStorage`], a directory (the default, for one server or a shared
//! volume), and [`S3FileStorage`], any S3 compatible object store (AWS S3,
//! MinIO, and the S3 APIs of other providers), so any number of servers can
//! share uploads without a shared filesystem.
//!
//! A stored file's URI is `local://<key>` with either backend. The scheme names
//! the site's file store, not the medium: item bodies, file fields and
//! `file_managed` rows keep the same URI when a site moves its files from a
//! directory to a bucket (`trovato files migrate-to-s3`), so nothing in the
//! database is rewritten. The move can be repeated while writes are stopped,
//! and undone only before the first upload or delete on the bucket: after that
//! the directory still holds files deleted since, which would be served with no
//! row (docs/cli-reference.md, `trovato files migrate-to-s3`).
//!
//! Neither backend hands out a URL into the store. Every file is served by
//! Trovato's own `/files/` route, which checks access first
//! (`routes/file.rs`); a CDN in front keeps a copy only of what an anonymous
//! visitor may fetch. So an S3 bucket is never public, and the only principal
//! that can read it is the server's own role (docs/design/production-hosting.md).

use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use async_trait::async_trait;
use bytes::Bytes;
use futures_core::stream::BoxStream;
use tokio::fs;
use tokio::io::AsyncWriteExt;
use tracing::{debug, warn};

use super::range::{ByteRange, resolve_range};

/// The error a backend returns when the file asked for is not stored.
///
/// [`FileService::load_file_data`](super::FileService::load_file_data) turns it
/// into `None`, which the serving routes answer with 404. Any other error is a
/// failure of the store itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageNotFound(pub String);

impl std::fmt::Display for StorageNotFound {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "file not found in storage: {}", self.0)
    }
}

impl std::error::Error for StorageNotFound {}

/// Whether `e` says the file is not stored (rather than that the store failed).
pub fn is_not_found(e: &anyhow::Error) -> bool {
    e.chain().any(|cause| {
        cause.downcast_ref::<StorageNotFound>().is_some()
            || cause
                .downcast_ref::<std::io::Error>()
                .is_some_and(|io| io.kind() == std::io::ErrorKind::NotFound)
    })
}

/// The startup check's error when the store could not be reached at all (a
/// connection, timeout or server error), as opposed to a definite answer
/// (no such bucket, access denied, other bytes read back).
///
/// A server refuses to start on a definite answer: that is a setting or
/// permission to fix, and the deploy should fail. On an unreachable store it
/// logs the error and starts, because the store being down is an outage that
/// heals itself, and a pod restarted during it would otherwise crash loop
/// until it ends (and, once every pod had turned over, take reads of the app
/// down with it).
#[derive(Debug)]
pub struct StoreUnreachable(pub String);

impl std::fmt::Display for StoreUnreachable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StoreUnreachable {}

/// A failed request to an S3 store, with the response body reduced to S3's
/// error `Code` and `Message`.
///
/// `object_store` puts the whole response body into its error text, and S3's
/// bodies can carry the caller's own credentials: a `SignatureDoesNotMatch`
/// body echoes the canonical request, `x-amz-security-token` header and all,
/// and an `ExpiredToken` body echoes the token as `<Token-0>`. Every S3 error
/// Trovato returns or logs is this type instead, so no session token reaches
/// a log, a status page or an error message.
#[derive(Debug)]
pub struct S3RequestFailed {
    message: String,
    outage: bool,
}

impl S3RequestFailed {
    /// Wrap `e`, keeping whether it was an outage and none of its body.
    fn new(e: &(dyn std::error::Error + 'static)) -> Self {
        let chain = std::iter::successors(Some(e), |cause| cause.source());
        let mut text = String::new();
        let mut outage = false;
        for cause in chain {
            outage |= is_outage(cause);
            let part = cause.to_string();
            if !text.contains(&part) {
                if !text.is_empty() {
                    text.push_str(": ");
                }
                text.push_str(&part);
            }
        }
        Self {
            message: redact_s3_text(&text),
            outage,
        }
    }
}

impl std::fmt::Display for S3RequestFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for S3RequestFailed {}

/// The Code and Message of an S3 error are kept, but an S3-compatible server
/// may write the caller's session token into its message ("invalid token
/// …"). Tokens and keys are long unbroken runs of base64 or hex; S3's own
/// words, bucket names and object keys are broken by spaces, `-`, `.` or `/`
/// well before this length.
const OPAQUE_RUN: usize = 24;

fn redact_opaque_runs(text: &str) -> String {
    let opaque = |c: char| c.is_ascii_alphanumeric() || matches!(c, '+' | '=' | '_');
    let mut out = String::with_capacity(text.len());
    let mut run = String::new();
    for c in text.chars().chain(std::iter::once(' ')) {
        if opaque(c) {
            run.push(c);
            continue;
        }
        if run.len() >= OPAQUE_RUN {
            out.push_str("[redacted]");
        } else {
            out.push_str(&run);
        }
        run.clear();
        out.push(c);
    }
    out.pop();
    out
}

/// `text` with every response body replaced by its S3 `Code` and `Message`,
/// and any security token or signature that is left cut out.
///
/// A body is whatever follows a status line (`non-2xx status code: 403
/// Forbidden: <body>` or `error response: <body>`); an XML `<Error>` keeps its
/// `Code` and `Message`, anything else is dropped whole. Then any
/// `x-amz-security-token`, `X-Amz-Signature` or `Signature=` value still in the
/// text (a URL in a transport error) is replaced.
/// The kept Code and Message also lose any long opaque run (`OPAQUE_RUN`).
pub fn redact_s3_text(text: &str) -> String {
    const MARKERS: [&str; 2] = ["non-2xx status code: ", "error response: "];
    let mut out = text.to_string();
    for marker in MARKERS {
        let Some(at) = out.find(marker) else { continue };
        let after = at + marker.len();
        let (status, body) = match marker {
            // `403 Forbidden: <body>`: keep the status, judge the body.
            "non-2xx status code: " => match out[after..].find(": ") {
                Some(colon) => (
                    out[after..after + colon].to_string(),
                    out[after + colon + 2..].to_string(),
                ),
                None => (out[after..].to_string(), String::new()),
            },
            _ => (String::new(), out[after..].to_string()),
        };
        let tag = |name: &str| {
            let open = format!("<{name}>");
            let close = format!("</{name}>");
            let start = body.find(&open)? + open.len();
            let end = body[start..].find(&close)? + start;
            Some(body[start..end].trim().to_string())
        };
        let tag = |name: &str| tag(name).map(|text| redact_opaque_runs(&text));
        let summary = match (tag("Code"), tag("Message")) {
            (Some(code), Some(message)) => format!("{code}: {message}"),
            (Some(code), None) => code,
            _ if body.trim().is_empty() => String::new(),
            _ => "(response body withheld)".to_string(),
        };
        let mut kept = out[..after].to_string();
        kept.push_str(&status);
        if !summary.is_empty() {
            if !status.is_empty() {
                kept.push_str(": ");
            }
            kept.push_str(&summary);
        }
        out = kept;
    }
    // Matched without regard to case (a header name, a query parameter); the
    // value may follow `=`, `:` or `: `.
    for secret in ["x-amz-security-token", "x-amz-signature", "signature"] {
        let mut from = 0;
        loop {
            // ASCII lowering keeps every byte offset where it was.
            let lower = out.to_ascii_lowercase();
            let Some(found) = lower[from..].find(secret) else {
                break;
            };
            let start = from + found + secret.len();
            let Some(sep) = out[start..].chars().next() else {
                break;
            };
            if sep != '=' && sep != ':' {
                from = start;
                continue;
            }
            let mut value_start = start + 1;
            while out[value_start..].starts_with(' ') {
                value_start += 1;
            }
            let value_end = out[value_start..]
                .find(|c: char| c.is_whitespace() || matches!(c, '&' | ',' | '"' | '<' | ')'))
                .map_or(out.len(), |i| value_start + i);
            out.replace_range(value_start..value_end, "[redacted]");
            from = value_start + "[redacted]".len();
        }
    }
    out
}

/// How long the startup check waits for the store's credentials. A store
/// with no credentials at all (an EKS pod with no Pod Identity association
/// falls back to the instance metadata service, which a pod cannot reach)
/// must fail the start: a timeout here refuses, where the store check's
/// timeout ([`REMOTE_STARTUP_CHECK_LIMIT`]) starts anyway.
pub const CREDENTIALS_CHECK_LIMIT: Duration = Duration::from_secs(5);

/// Whether one cause in an S3 error chain says the store gave no definite
/// answer: a transport failure (connect, send, time out, interrupted), or a
/// 5xx, 408 or 429 status after the client's retries. A 3xx (the region's
/// bare redirect) and every other 4xx are definite answers about a setting,
/// so a bad `S3_REGION` or `S3_ENDPOINT` fails the deploy. `object_store`
/// keeps the status type private, so the status is read from its message.
fn is_outage(cause: &(dyn std::error::Error + 'static)) -> bool {
    use object_store::client::{HttpError, HttpErrorKind};
    if let Some(failed) = cause.downcast_ref::<S3RequestFailed>() {
        return failed.outage;
    }
    if let Some(http) = cause.downcast_ref::<HttpError>() {
        return !matches!(http.kind(), HttpErrorKind::Decode);
    }
    let text = cause.to_string();
    text.strip_prefix("Server returned non-2xx status code: ")
        .and_then(|rest| rest.get(..3))
        .is_some_and(|code| code.starts_with('5') || code == "408" || code == "429")
}

/// Whether `e` is [`StoreUnreachable`].
pub fn is_unreachable(e: &anyhow::Error) -> bool {
    e.chain()
        .any(|cause| cause.downcast_ref::<StoreUnreachable>().is_some())
}

/// How long the startup check waits for a remote store before starting anyway.
pub const REMOTE_STARTUP_CHECK_LIMIT: std::time::Duration = std::time::Duration::from_secs(8);

/// The startup check: `Ok` when the server may start, `Err` when it must not.
///
/// A directory (`local_dir` is `Some`) must pass in full, however long it
/// takes: a hung uploads mount is not an outage of another service but this
/// server's own disk, and a server that starts on it cannot store anything.
/// A remote store that answers definitely (no such bucket, denied, wrong
/// region) stops the start; one that cannot be reached, or does not answer
/// within [`REMOTE_STARTUP_CHECK_LIMIT`], is logged and the server starts, so
/// a pod restarted during the store's outage does not crash loop.
///
/// Before any of that, a remote store must have credentials
/// ([`FileStorage::check_credentials`]): a missing role is a setting to fix,
/// whatever the reason the credential source did not answer.
pub async fn startup_check(store: &dyn FileStorage) -> Result<()> {
    if store.local_dir().is_some() {
        return store.check_usable().await;
    }
    // No credentials is a definite answer, never an outage: a pod with no
    // Pod Identity must fail its deploy, not start and fail every upload.
    store.check_credentials().await?;
    match tokio::time::timeout(REMOTE_STARTUP_CHECK_LIMIT, store.check_usable()).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) if is_unreachable(&e) => {
            tracing::error!(error = %format!("{e:#}"), "file store unreachable at startup; starting anyway");
            Ok(())
        }
        Ok(Err(e)) => Err(e),
        Err(_) => {
            tracing::error!(
                store = %store.describe(),
                "file store did not answer the startup check within {} seconds; starting anyway",
                REMOTE_STARTUP_CHECK_LIMIT.as_secs()
            );
            Ok(())
        }
    }
}

/// What [`FileStorage::read_stream`] returns: the file's total size, the
/// half-open byte span `[start, end)` actually returned (the whole file when
/// no range was asked for), and the bytes of that span as a stream, never
/// the whole file held in memory at once by a real backend.
pub struct FileStream {
    /// The file's total size, regardless of how much of it `stream` carries.
    pub total: u64,
    /// The first byte `stream` carries.
    pub start: u64,
    /// One past the last byte `stream` carries.
    pub end: u64,
    /// The bytes of `[start, end)`, in order.
    pub stream: BoxStream<'static, Result<Bytes>>,
}

impl std::fmt::Debug for FileStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileStream")
            .field("total", &self.total)
            .field("start", &self.start)
            .field("end", &self.end)
            .finish_non_exhaustive()
    }
}

/// A [`FileStream`] over bytes already in memory: what the default
/// [`FileStorage::read_stream`] implementation uses, and what an image style
/// derivative's first request serves the bytes [`super::service`] just made
/// with, before a second read of the store. A range naming bytes past the end
/// is [`RangeNotSatisfiable`](super::range::RangeNotSatisfiable) ([`is_range_not_satisfiable`](super::range::is_range_not_satisfiable)).
pub fn memory_stream(data: Vec<u8>, range: Option<ByteRange>) -> Result<FileStream> {
    let total = data.len() as u64;
    let (start, end) = resolve_range(range, total)?;
    let slice = if start == 0 && end == total {
        data
    } else {
        data[start as usize..end as usize].to_vec()
    };
    Ok(FileStream {
        total,
        start,
        end,
        stream: Box::pin(tokio_stream::once(Ok(Bytes::from(slice)))),
    })
}

/// Whether `name` can be one directory under `styles/`: a style segment, a
/// machine name with an optional `.<version>`, never a path or `..`.
fn is_style_dir_name(name: &str) -> bool {
    crate::services::image_style::split_segment(name).is_some()
}

/// The style tree of the site prefix `site`, `{site}/styles`, when `site` is
/// a site prefix (a key component no traversal can come from).
fn site_styles_root(site: &str) -> Result<String> {
    if crate::file::prefix::prefix_of(&format!("{site}/styles")) != Some(site) {
        anyhow::bail!("not a site prefix: {site}");
    }
    Ok(format!("{site}/styles"))
}

/// File storage backend trait.
#[async_trait]
pub trait FileStorage: Send + Sync {
    /// Write data to storage at the given URI, replacing what was there. A
    /// reader sees the old bytes or the new ones, never a mix.
    async fn write(&self, uri: &str, data: &[u8]) -> Result<()>;

    /// Store owned bytes without copying a complete volume into the S3 request.
    async fn write_bytes(&self, uri: &str, data: Bytes) -> Result<()> {
        self.write(uri, &data).await
    }

    /// Read data from storage at the given URI. A URI with nothing stored is
    /// a [`StorageNotFound`] error (see [`is_not_found`]).
    async fn read(&self, uri: &str) -> Result<Vec<u8>>;

    /// Read all or part of a file as a stream, without holding it whole in
    /// memory: what the serving routes use, so a visitor streaming video, or a
    /// `Range` request seeking inside a large file, never makes this server
    /// buffer the file. A URI with nothing stored is a [`StorageNotFound`]
    /// error; a `range` naming bytes past the file's end is
    /// [`RangeNotSatisfiable`](super::range::RangeNotSatisfiable).
    ///
    /// The default implementation reads the whole file with [`Self::read`]
    /// and slices it in memory: correct for every backend, just not streamed.
    /// Only a test double relies on it; [`LocalFileStorage`] and
    /// [`S3FileStorage`] both override it with a real stream.
    async fn read_stream(&self, uri: &str, range: Option<ByteRange>) -> Result<FileStream> {
        let data = self.read(uri).await?;
        memory_stream(data, range)
    }

    /// Delete a file from storage. Deleting a file that is not there succeeds.
    async fn delete(&self, uri: &str) -> Result<()>;

    /// Style directories that can contain cached copies of an original.
    async fn stored_styles(&self) -> Result<Vec<String>> {
        Ok(Vec::new())
    }

    /// Remove every derivative stored under the style directory `style`
    /// (`styles/<style>/...`). A directory that is not there is removed
    /// already. The default, for a store with no style directories, does
    /// nothing.
    async fn delete_style(&self, style: &str) -> Result<()> {
        let _ = style;
        Ok(())
    }

    /// Style directories under the site prefix `site`'s own tree
    /// (`{site}/styles/<style>/...`, hosted tenancy S16). The default, for a
    /// store with no style directories, lists none.
    async fn stored_site_styles(&self, site: &str) -> Result<Vec<String>> {
        let _ = site;
        Ok(Vec::new())
    }

    /// Remove every derivative under `{site}/styles/<style>/`. A directory
    /// that is not there is removed already. The default does nothing.
    async fn delete_site_style(&self, site: &str, style: &str) -> Result<()> {
        let _ = (site, style);
        Ok(())
    }

    /// Check if a file exists.
    async fn exists(&self, uri: &str) -> Result<bool>;

    /// Get the public URL for a file.
    fn public_url(&self, uri: &str) -> String;

    /// Get the storage scheme (e.g., "local", "s3").
    fn scheme(&self) -> &'static str;

    /// The directory files are written to, for a storage that is a local
    /// directory: what the status report checks is writable.
    fn local_dir(&self) -> Option<&std::path::Path> {
        None
    }

    /// Prove this server can write, read back and delete a file in the store.
    ///
    /// Run once at startup and by the status report, so a store this server
    /// cannot use (a broken mount, a missing bucket, a role without the right
    /// permissions) fails the deploy, not the first upload.
    async fn check_usable(&self) -> Result<()>;

    /// Prove this server holds credentials for the store, within
    /// [`CREDENTIALS_CHECK_LIMIT`]. A store that needs none (a directory)
    /// passes. Failing it is always a definite answer: the server must not
    /// start.
    async fn check_credentials(&self) -> Result<()> {
        Ok(())
    }

    /// Where files go, for messages: a directory, or a bucket and prefix.
    /// Never includes a credential.
    fn describe(&self) -> String;
}

/// Reject a storage key that could name something outside the store: a `..`
/// or `.` component, an empty component, a leading `/`, a backslash or NUL.
fn checked_key(uri: &str) -> Result<&str> {
    let key = uri
        .strip_prefix("local://")
        .context("invalid storage URI, must start with local://")?;
    if key.is_empty()
        || key.starts_with('/')
        || key.contains('\\')
        || key.contains('\0')
        || key
            .split('/')
            .any(|c| c.is_empty() || c == "." || c == "..")
    {
        anyhow::bail!("directory traversal not allowed in storage URI");
    }
    Ok(key)
}

/// Prove this server can write, read back and delete a file in `dir`.
///
/// Run once at startup against `UPLOADS_DIR`. A directory this server cannot
/// use would otherwise surface only when someone uploads a file, and on several
/// servers only on the one whose mount is broken. The sentinel's name is unique
/// so servers starting together against a shared volume never touch each
/// other's.
pub async fn check_writable(dir: &std::path::Path) -> Result<()> {
    let fail = |step: &str, e: &dyn std::fmt::Display| {
        anyhow::anyhow!(
            "the uploads directory {} is not usable: could not {step} a test file ({e}). \
             Set UPLOADS_DIR to a directory this server can write, read and delete in \
             (on several servers, the volume they share).",
            dir.display()
        )
    };
    fs::create_dir_all(dir)
        .await
        .map_err(|e| fail("create the directory for", &e))?;
    let sentinel = dir.join(format!(".trovato-write-check-{}", uuid::Uuid::now_v7()));
    let expected = sentinel.to_string_lossy().into_owned();
    fs::write(&sentinel, expected.as_bytes())
        .await
        .map_err(|e| fail("write", &e))?;
    let read = fs::read(&sentinel).await;
    let removed = fs::remove_file(&sentinel).await;
    match read {
        Ok(bytes) if bytes == expected.as_bytes() => {}
        Ok(_) => return Err(fail("read back", &"its contents differed")),
        Err(e) => return Err(fail("read back", &e)),
    }
    removed.map_err(|e| fail("delete", &e))?;
    Ok(())
}

/// Where uploaded files are stored, from `FILE_STORAGE` and the `S3_*`
/// settings. `local` (a directory, `UPLOADS_DIR`) is the default.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StorageConfig {
    /// A local directory: `UPLOADS_DIR`.
    Local,
    /// An S3 compatible bucket.
    S3(S3Config),
}

/// The settings of an S3 compatible store.
///
/// Credentials are not here: they come from the standard AWS sources the
/// client reads itself (EKS Pod Identity, IRSA web identity, the instance
/// role, or `AWS_ACCESS_KEY_ID`/`AWS_SECRET_ACCESS_KEY` for a self hosted
/// store such as MinIO), so no key is ever part of Trovato's own settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct S3Config {
    /// `S3_BUCKET`.
    pub bucket: String,
    /// `S3_REGION` (else `AWS_REGION`, else `us-east-1`).
    pub region: Option<String>,
    /// `S3_ENDPOINT`: a non-AWS store, such as `http://127.0.0.1:9000`.
    pub endpoint: Option<String>,
    /// `S3_PREFIX`: a key prefix, for a bucket shared with other data.
    pub prefix: Option<String>,
    /// `S3_ALLOW_HTTP`: allow a plain `http://` endpoint (a local MinIO).
    pub allow_http: bool,
}

/// Build the storage `config` names.
pub fn build_storage(
    config: &StorageConfig,
    uploads_dir: &std::path::Path,
    files_url: &str,
) -> Result<std::sync::Arc<dyn FileStorage>> {
    Ok(match config {
        StorageConfig::Local => std::sync::Arc::new(LocalFileStorage::new(uploads_dir, files_url)),
        StorageConfig::S3(s3) => std::sync::Arc::new(S3FileStorage::new(s3, files_url)?),
    })
}

/// An S3 compatible object store.
pub struct S3FileStorage {
    store: object_store::aws::AmazonS3,
    bucket: String,
    prefix: Option<String>,
    base_url: String,
}

impl S3FileStorage {
    /// Build a client for `config`, serving under `base_url` (`FILES_URL`).
    ///
    /// Failures are reported quickly: a request gets 5 seconds to connect and
    /// 30 to finish, and a failed request is retried at most three times while
    /// less than ten seconds have passed. A request is waiting, and a store that
    /// is down for longer is better reported than hidden.
    pub fn new(config: &S3Config, base_url: impl Into<String>) -> Result<Self> {
        use object_store::aws::AmazonS3Builder;
        use object_store::{BackoffConfig, ClientOptions, RetryConfig};

        let mut builder = AmazonS3Builder::from_env().with_bucket_name(&config.bucket);
        if let Some(region) = &config.region {
            builder = builder.with_region(region);
        }
        if let Some(endpoint) = &config.endpoint {
            builder = builder.with_endpoint(endpoint);
        }
        // `allow_http` is a client option: set it on the options, which
        // replace any set before.
        let store = builder
            .with_client_options(
                ClientOptions::new()
                    .with_timeout(Duration::from_secs(30))
                    .with_connect_timeout(Duration::from_secs(5))
                    .with_allow_http(config.allow_http),
            )
            .with_retry(RetryConfig {
                backoff: BackoffConfig::default(),
                max_retries: 3,
                retry_timeout: Duration::from_secs(10),
            })
            .build()
            .with_context(|| format!("failed to configure S3 bucket {}", config.bucket))?;
        let prefix = config
            .prefix
            .as_deref()
            .map(|p| p.trim_matches('/'))
            .filter(|p| !p.is_empty())
            .map(str::to_string);
        Ok(Self {
            store,
            bucket: config.bucket.clone(),
            prefix,
            base_url: base_url.into(),
        })
    }

    /// The object path for `uri`.
    fn object_path(&self, uri: &str) -> Result<object_store::path::Path> {
        let key = checked_key(uri)?;
        let full = match &self.prefix {
            Some(prefix) => format!("{prefix}/{key}"),
            None => key.to_string(),
        };
        object_store::path::Path::parse(&full).context("invalid storage key")
    }

    /// Map a client error, turning "no such key" into [`StorageNotFound`].
    fn map_err(uri: &str, e: object_store::Error, what: &str) -> anyhow::Error {
        match e {
            object_store::Error::NotFound { .. } => StorageNotFound(uri.to_string()).into(),
            other => anyhow::Error::new(S3RequestFailed::new(&other))
                .context(format!("failed to {what} {uri}")),
        }
    }
}

impl S3FileStorage {
    /// The style directories under the tree `root` (`styles`, or a site's
    /// `{site}/styles`).
    async fn styles_under(&self, root: &str) -> Result<Vec<String>> {
        use object_store::ObjectStore;
        let root = self.object_path(&format!("local://{root}"))?;
        let listed = self.store.list_with_delimiter(Some(&root)).await?;
        Ok(listed
            .common_prefixes
            .iter()
            .filter_map(|path| path.filename().map(str::to_owned))
            .collect())
    }

    /// Remove every object under `{root}/{style}/`.
    async fn delete_style_under(&self, root: &str, style: &str) -> Result<()> {
        use object_store::{ObjectStore, ObjectStoreExt};
        use tokio_stream::StreamExt;
        if !is_style_dir_name(style) {
            anyhow::bail!("not a style directory: {style}");
        }
        let root = self.object_path(&format!("local://{root}/{style}"))?;
        let mut listed = self.store.list(Some(&root));
        while let Some(meta) = listed.next().await {
            let meta = meta?;
            match self.store.delete(&meta.location).await {
                Ok(()) | Err(object_store::Error::NotFound { .. }) => {}
                Err(e) => return Err(Self::map_err(style, e, "delete")),
            }
        }
        Ok(())
    }
}

#[async_trait]
impl FileStorage for S3FileStorage {
    async fn write(&self, uri: &str, data: &[u8]) -> Result<()> {
        self.write_bytes(uri, Bytes::copy_from_slice(data)).await
    }

    async fn write_bytes(&self, uri: &str, data: Bytes) -> Result<()> {
        let size = data.len();
        use object_store::ObjectStoreExt;
        let path = self.object_path(uri)?;
        self.store
            .put(&path, object_store::PutPayload::from(data))
            .await
            .map_err(|e| Self::map_err(uri, e, "write"))?;
        debug!(uri = %uri, size, "file written to S3");
        Ok(())
    }

    async fn read(&self, uri: &str) -> Result<Vec<u8>> {
        use object_store::ObjectStoreExt;
        let path = self.object_path(uri)?;
        let got = self
            .store
            .get(&path)
            .await
            .map_err(|e| Self::map_err(uri, e, "read"))?;
        let bytes = got
            .bytes()
            .await
            .map_err(|e| Self::map_err(uri, e, "read"))?;
        Ok(bytes.to_vec())
    }

    async fn read_stream(&self, uri: &str, range: Option<ByteRange>) -> Result<FileStream> {
        use object_store::{GetOptions, GetRange, ObjectStore, ObjectStoreExt};
        use tokio_stream::StreamExt;
        let path = self.object_path(uri)?;

        // No range: one GET gives the bytes and the object's size together.
        if range.is_none() {
            let got = self
                .store
                .get(&path)
                .await
                .map_err(|e| Self::map_err(uri, e, "read"))?;
            let total = got.meta.size;
            let (start, end) = (got.range.start, got.range.end);
            let stream = got
                .into_stream()
                .map(|r| r.map_err(|e| anyhow::Error::new(e).context("failed to stream from S3")));
            return Ok(FileStream {
                total,
                start,
                end,
                stream: Box::pin(stream),
            });
        }

        // A range needs the real size first, both to answer `416` without a
        // second request and to translate a `Suffix` into the bounded range
        // the store is asked for.
        let meta = self
            .store
            .head(&path)
            .await
            .map_err(|e| Self::map_err(uri, e, "read"))?;
        let total = meta.size;
        let (start, end) = resolve_range(range, total)?;
        let get_range = (start > 0 || end < total).then_some(GetRange::Bounded(start..end));
        let got = self
            .store
            .get_opts(
                &path,
                GetOptions {
                    range: get_range,
                    ..Default::default()
                },
            )
            .await
            .map_err(|e| Self::map_err(uri, e, "read"))?;
        let stream = got
            .into_stream()
            .map(|r| r.map_err(|e| anyhow::Error::new(e).context("failed to stream from S3")));
        Ok(FileStream {
            total,
            start,
            end,
            stream: Box::pin(stream),
        })
    }

    async fn delete(&self, uri: &str) -> Result<()> {
        use object_store::ObjectStoreExt;
        let path = self.object_path(uri)?;
        match self.store.delete(&path).await {
            Ok(()) | Err(object_store::Error::NotFound { .. }) => Ok(()),
            Err(e) => Err(Self::map_err(uri, e, "delete")),
        }
    }

    async fn stored_styles(&self) -> Result<Vec<String>> {
        self.styles_under("styles").await
    }

    async fn delete_style(&self, style: &str) -> Result<()> {
        self.delete_style_under("styles", style).await
    }

    async fn stored_site_styles(&self, site: &str) -> Result<Vec<String>> {
        self.styles_under(&site_styles_root(site)?).await
    }

    async fn delete_site_style(&self, site: &str, style: &str) -> Result<()> {
        self.delete_style_under(&site_styles_root(site)?, style)
            .await
    }

    async fn exists(&self, uri: &str) -> Result<bool> {
        use object_store::ObjectStoreExt;
        let path = self.object_path(uri)?;
        match self.store.head(&path).await {
            Ok(_) => Ok(true),
            Err(object_store::Error::NotFound { .. }) => Ok(false),
            Err(e) => Err(Self::map_err(uri, e, "check")),
        }
    }

    fn public_url(&self, uri: &str) -> String {
        let path = uri.strip_prefix("local://").unwrap_or(uri);
        format!("{}/{}", self.base_url.trim_end_matches('/'), path)
    }

    fn scheme(&self) -> &'static str {
        "s3"
    }

    async fn check_credentials(&self) -> Result<()> {
        let refused = |why: String| {
            anyhow::anyhow!(
                "the file store {} is not usable: this server has no credentials for it ({why}). \
                 On EKS, give the service account a Pod Identity association; elsewhere set \
                 AWS_ACCESS_KEY_ID and AWS_SECRET_ACCESS_KEY, or run with an instance role.",
                self.describe()
            )
        };
        match tokio::time::timeout(
            CREDENTIALS_CHECK_LIMIT,
            self.store.credentials().get_credential(),
        )
        .await
        {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(e)) => Err(refused(S3RequestFailed::new(&e).to_string())),
            Err(_) => Err(refused(format!(
                "no credential source answered within {} seconds",
                CREDENTIALS_CHECK_LIMIT.as_secs()
            ))),
        }
    }

    async fn check_usable(&self) -> Result<()> {
        let uri = format!("local://.trovato-write-check-{}", uuid::Uuid::now_v7());
        self.check_credentials().await?;
        let fail = |step: &str, e: &anyhow::Error| {
            let message = format!(
                "the file store {} is not usable: could not {step} a test file ({e:#}). \
                 Check S3_BUCKET, S3_REGION and S3_ENDPOINT, and that this server's \
                 role may put, get and delete objects there.",
                self.describe()
            );
            // Only no answer at all, or a server error, is the store being
            // down; anything else (no such bucket, denied, the wrong region)
            // is a definite answer about a setting.
            let transient = e.chain().any(is_outage);
            if transient {
                anyhow::Error::new(StoreUnreachable(message))
            } else {
                anyhow::anyhow!(message)
            }
        };
        self.write(&uri, uri.as_bytes())
            .await
            .map_err(|e| fail("write", &e))?;
        let read = self.read(&uri).await;
        let removed = self.delete(&uri).await;
        match read {
            Ok(bytes) if bytes == uri.as_bytes() => {}
            Ok(_) => {
                return Err(fail("read back", &anyhow::anyhow!("its contents differed")));
            }
            Err(e) => return Err(fail("read back", &e)),
        }
        removed.map_err(|e| fail("delete", &e))?;
        Ok(())
    }

    fn describe(&self) -> String {
        match &self.prefix {
            Some(prefix) => format!("s3://{}/{prefix}", self.bucket),
            None => format!("s3://{}", self.bucket),
        }
    }
}

impl std::fmt::Debug for S3FileStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The client holds credentials; print only where files go.
        f.debug_struct("S3FileStorage")
            .field("bucket", &self.bucket)
            .field("prefix", &self.prefix)
            .field("base_url", &self.base_url)
            .finish()
    }
}

/// Local filesystem storage.
pub struct LocalFileStorage {
    /// Base path for file storage.
    base_path: PathBuf,
    /// Base URL for public file access.
    base_url: String,
}

impl LocalFileStorage {
    /// The style directories in the directory `root`.
    async fn styles_in(root: &std::path::Path) -> Result<Vec<String>> {
        let mut styles = Vec::new();
        let mut dirs = match fs::read_dir(root).await {
            Ok(dirs) => dirs,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(styles),
            Err(error) => return Err(error.into()),
        };
        while let Some(entry) = dirs.next_entry().await? {
            if entry.file_type().await?.is_dir()
                && let Ok(name) = entry.file_name().into_string()
            {
                styles.push(name);
            }
        }
        Ok(styles)
    }

    /// Remove the style directory `style` in the directory `root`.
    async fn delete_style_in(root: &std::path::Path, style: &str) -> Result<()> {
        if !is_style_dir_name(style) {
            anyhow::bail!("not a style directory: {style}");
        }
        match fs::remove_dir_all(root.join(style)).await {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(anyhow::Error::new(e).context("failed to delete a style directory")),
        }
    }

    /// Create a new local file storage.
    pub fn new(base_path: impl Into<PathBuf>, base_url: impl Into<String>) -> Self {
        Self {
            base_path: base_path.into(),
            base_url: base_url.into(),
        }
    }

    /// Parse a local:// URI to get the path under the base directory.
    ///
    /// Rejects `..`, `.` and empty components and a leading `/` (which
    /// `Path::join` would treat as absolute), so a URI can never name a file
    /// outside the directory.
    fn parse_uri(&self, uri: &str) -> Result<PathBuf> {
        Ok(self.base_path.join(checked_key(uri)?))
    }
}

#[async_trait]
impl FileStorage for LocalFileStorage {
    async fn write(&self, uri: &str, data: &[u8]) -> Result<()> {
        let path = self.parse_uri(uri)?;

        // Create parent directories if needed
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .await
                .context("failed to create directories")?;
        }

        // Write beside the target, then rename over it, so a reader on this or
        // another server sees the old bytes or the new ones, never a mix.
        // The temporary name is short and fixed in length, so a stored name
        // near the file system's 255-byte limit still has room.
        path.file_name().context("storage URI names no file")?;
        let temp = path.with_file_name(format!(".trovato-tmp-{}", uuid::Uuid::now_v7().simple()));
        let written = async {
            let mut file = fs::File::create(&temp)
                .await
                .context("failed to create file")?;
            file.write_all(data).await.context("failed to write file")?;
            file.flush().await.context("failed to flush file")?;
            fs::rename(&temp, &path)
                .await
                .context("failed to move file into place")
        }
        .await;
        if written.is_err() {
            let _ = fs::remove_file(&temp).await;
        }
        written?;

        debug!(uri = %uri, path = ?path, size = data.len(), "file written");
        Ok(())
    }

    async fn read(&self, uri: &str) -> Result<Vec<u8>> {
        let path = self.parse_uri(uri)?;
        let data = match fs::read(&path).await {
            Ok(data) => data,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(StorageNotFound(uri.to_string()).into());
            }
            Err(e) => return Err(anyhow::Error::new(e).context("failed to read file")),
        };
        debug!(uri = %uri, size = data.len(), "file read");
        Ok(data)
    }

    async fn read_stream(&self, uri: &str, range: Option<ByteRange>) -> Result<FileStream> {
        use tokio::io::{AsyncReadExt, AsyncSeekExt};
        use tokio_stream::StreamExt;

        let path = self.parse_uri(uri)?;
        let mut file = match fs::File::open(&path).await {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Err(StorageNotFound(uri.to_string()).into());
            }
            Err(e) => return Err(anyhow::Error::new(e).context("failed to open file")),
        };
        let total = file.metadata().await.context("failed to stat file")?.len();
        let (start, end) = resolve_range(range, total)?;
        if start > 0 {
            file.seek(std::io::SeekFrom::Start(start))
                .await
                .context("failed to seek file")?;
        }
        let stream = tokio_util::io::ReaderStream::new(file.take(end - start))
            .map(|r| r.map_err(|e| anyhow::Error::new(e).context("failed to read file")));
        debug!(uri = %uri, start, end, total, "file streamed");
        Ok(FileStream {
            total,
            start,
            end,
            stream: Box::pin(stream),
        })
    }

    async fn delete(&self, uri: &str) -> Result<()> {
        let path = self.parse_uri(uri)?;

        // One step, not a check and then a removal: another remover (a second
        // server's sweep, the command that handed an import over) can take
        // the file between the two, and a file already gone is what a delete
        // asks for.
        match fs::remove_file(&path).await {
            Ok(()) => debug!(uri = %uri, "file deleted"),
            // A path under a regular file cannot exist either, as the check
            // this replaced found.
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                warn!(uri = %uri, "file not found for deletion");
            }
            Err(e) => return Err(anyhow::Error::new(e).context("failed to delete file")),
        }

        Ok(())
    }
    async fn stored_styles(&self) -> Result<Vec<String>> {
        Self::styles_in(&self.base_path.join("styles")).await
    }

    async fn delete_style(&self, style: &str) -> Result<()> {
        Self::delete_style_in(&self.base_path.join("styles"), style).await
    }

    async fn stored_site_styles(&self, site: &str) -> Result<Vec<String>> {
        Self::styles_in(&self.base_path.join(site_styles_root(site)?)).await
    }

    async fn delete_site_style(&self, site: &str, style: &str) -> Result<()> {
        Self::delete_style_in(&self.base_path.join(site_styles_root(site)?), style).await
    }

    async fn exists(&self, uri: &str) -> Result<bool> {
        let path = self.parse_uri(uri)?;
        match fs::try_exists(&path).await {
            Ok(found) => Ok(found),
            // Neither can exist: a path under a regular file, and a name longer
            // than the file system takes.
            Err(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NotADirectory | std::io::ErrorKind::InvalidFilename
                ) =>
            {
                Ok(false)
            }
            Err(e) => Err(anyhow::Error::new(e).context("failed to look for file")),
        }
    }

    fn public_url(&self, uri: &str) -> String {
        let path = uri.strip_prefix("local://").unwrap_or(uri);
        format!("{}/{}", self.base_url.trim_end_matches('/'), path)
    }

    fn scheme(&self) -> &'static str {
        "local"
    }

    fn local_dir(&self) -> Option<&std::path::Path> {
        Some(&self.base_path)
    }

    async fn check_usable(&self) -> Result<()> {
        check_writable(&self.base_path).await
    }

    fn describe(&self) -> String {
        self.base_path.display().to_string()
    }
}

impl std::fmt::Debug for LocalFileStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalFileStorage")
            .field("base_path", &self.base_path)
            .field("base_url", &self.base_url)
            .finish()
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    //! Tests marked `SECURITY REGRESSION TEST` verify fixes for specific security
    //! findings from Epic 27. Do not remove without security review.

    use super::*;
    use crate::file::service::sanitize_filename;

    // SECURITY REGRESSION TEST — Story 27.6 Finding #2: path traversal prevention
    #[test]
    fn test_sanitize_filename() {
        assert_eq!(sanitize_filename("test.jpg"), "test.jpg");
        assert_eq!(sanitize_filename("my file.jpg"), "my_file.jpg");
        assert_eq!(sanitize_filename("../../etc/passwd"), "passwd");
        assert_eq!(sanitize_filename("test<script>.jpg"), "test_script_.jpg");
    }

    // SECURITY REGRESSION TEST — Story 27.6 Finding #2: path traversal attack vectors
    #[test]
    fn test_sanitize_filename_traversal_vectors() {
        // Unix-style traversal
        assert_eq!(sanitize_filename("../../../etc/shadow"), "shadow");
        // Windows-style backslash traversal (backslashes replaced with underscores on Unix)
        let result = sanitize_filename("..\\..\\windows\\system32\\config");
        assert!(!result.contains('\\'), "backslashes should be sanitized");
        // Null byte injection (stripped by Path::file_name)
        let result = sanitize_filename("shell.php\0.jpg");
        assert!(!result.contains('\0'));
        // Double encoding attempt: % is not in the allowed charset, replaced with _
        let result = sanitize_filename("..%2F..%2Fetc%2Fpasswd");
        assert!(!result.contains('%'), "percent signs should be sanitized");
        assert!(!result.contains('/'), "slashes should not appear");
    }

    #[test]
    fn test_public_url() {
        let storage = LocalFileStorage::new("/tmp/uploads", "https://example.com/files");
        let url = storage.public_url("local://2026/02/abc123_test.jpg");

        assert_eq!(url, "https://example.com/files/2026/02/abc123_test.jpg");
    }

    #[tokio::test]
    async fn a_usable_uploads_directory_passes_and_is_left_as_it_was() {
        let dir = std::env::temp_dir().join(format!("trovato-uploads-{}", uuid::Uuid::now_v7()));
        check_writable(&dir)
            .await
            .expect("a fresh directory is usable");
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().collect();
        assert!(left.is_empty(), "the sentinel was left behind: {left:?}");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A path no file can have is absent, not a failed lookup.
    #[tokio::test]
    async fn a_path_that_cannot_exist_is_absent() {
        let dir = tempfile::tempdir().unwrap();
        let storage = LocalFileStorage::new(dir.path(), "/files");
        storage.write("local://a.txt", b"a").await.unwrap();
        assert!(storage.exists("local://a.txt").await.unwrap());
        for uri in [
            "local://b.txt".to_owned(),
            "local://a.txt/b.txt".to_owned(),
            format!("local://{}", "n".repeat(400)),
        ] {
            assert!(!storage.exists(&uri).await.unwrap(), "{uri}");
        }
    }

    /// Two servers removing the same file at once (an import's upload: the
    /// command that handed it over, and a server's sweep of finished jobs)
    /// both succeed: a file another remover took first is removed, not an
    /// error. B575b: the check for the file and its removal were two steps, and
    /// a remover that lost the race between them failed with "No such file".
    #[tokio::test(flavor = "multi_thread", worker_threads = 8)]
    async fn concurrent_deletes_of_one_file_all_succeed() {
        /// Removes the test's directory however the test ends.
        struct Scratch(std::path::PathBuf);
        impl Drop for Scratch {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = std::env::temp_dir().join(format!("trovato-deletes-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(&dir).unwrap();
        let _scratch = Scratch(dir.clone());
        let storage = std::sync::Arc::new(LocalFileStorage::new(&dir, "https://example.com"));
        const REMOVERS: usize = 8;
        let mut failures = Vec::new();
        for round in 0..200 {
            let uri = format!("local://race-{round}.json");
            storage.write(&uri, b"{}\n").await.unwrap();
            let start = std::sync::Arc::new(tokio::sync::Barrier::new(REMOVERS));
            let removers: Vec<_> = (0..REMOVERS)
                .map(|_| {
                    let (storage, start, uri) = (storage.clone(), start.clone(), uri.clone());
                    tokio::spawn(async move {
                        start.wait().await;
                        storage.delete(&uri).await
                    })
                })
                .collect();
            for remover in removers {
                if let Err(e) = remover.await.unwrap() {
                    failures.push(format!("{uri}: {e:#}"));
                }
            }
            assert!(!storage.exists(&uri).await.unwrap(), "{uri} is gone");
        }
        assert!(
            failures.is_empty(),
            "{} failed: {failures:?}",
            failures.len()
        );
    }

    #[tokio::test]
    async fn an_unusable_uploads_directory_is_refused_by_name() {
        // A path under a regular file can never be created.
        let file = std::env::temp_dir().join(format!("trovato-not-a-dir-{}", uuid::Uuid::now_v7()));
        std::fs::write(&file, b"x").unwrap();
        let dir = file.join("uploads");
        let err = check_writable(&dir).await.expect_err("must refuse");
        let message = err.to_string();
        assert!(message.contains(&dir.display().to_string()), "{message}");
        assert!(message.contains("UPLOADS_DIR"), "{message}");
        std::fs::remove_file(&file).unwrap();
    }

    // SECURITY REGRESSION TEST — BG16 part 2: no S3 response body and no
    // session token or signature reaches a log.
    const TOKEN: &str = "IQoJb3JpZ2luX2VjEXAMPLETOKEN";

    #[test]
    fn redact_keeps_the_code_and_message_of_an_s3_error_body() {
        let text = format!(
            "Error performing PUT https://b.s3.amazonaws.com/x: Server returned non-2xx status code: \
             403 Forbidden: <?xml version=\"1.0\"?><Error><Code>SignatureDoesNotMatch</Code>\
             <Message>The request signature we calculated does not match</Message>\
             <CanonicalRequest>PUT /x\nx-amz-security-token:{TOKEN}\n</CanonicalRequest></Error>"
        );
        let out = redact_s3_text(&text);
        assert!(!out.contains(TOKEN), "{out}");
        assert!(!out.contains("CanonicalRequest"), "{out}");
        assert!(
            out.ends_with(
                "403 Forbidden: SignatureDoesNotMatch: The request signature we calculated does not match"
            ),
            "{out}"
        );
    }

    #[test]
    fn redact_cuts_a_token_an_s3_compatible_server_puts_in_its_message() {
        let token = "SESSIONTOKEN0192f3a4b5c6d7e8f9a0b1c2d3e4f5a6";
        let out = redact_s3_text(&format!(
            "Server returned non-2xx status code: 403 Forbidden: <Error><Code>InvalidToken</Code>\
             <Message>invalid token {token}</Message></Error>"
        ));
        assert!(!out.contains(token), "{out}");
        assert!(
            out.ends_with("403 Forbidden: InvalidToken: invalid token [redacted]"),
            "{out}"
        );
        // Ordinary messages, bucket names and keys stay whole.
        let out = redact_s3_text(
            "Server returned non-2xx status code: 404 Not Found: <Error><Code>NoSuchKey</Code>\
             <Message>The specified key does not exist: files/2026/11/a-photo-of-the-lake.jpg \
             in trovato-files-eu-south-1-prod</Message></Error>",
        );
        assert!(
            out.ends_with(
                "404 Not Found: NoSuchKey: The specified key does not exist: \
                 files/2026/11/a-photo-of-the-lake.jpg in trovato-files-eu-south-1-prod"
            ),
            "{out}"
        );
    }

    #[test]
    fn redact_withholds_a_body_that_is_not_an_s3_error() {
        let out = redact_s3_text(&format!(
            "Server returned non-2xx status code: 502 Bad Gateway: <html>proxy {TOKEN}</html>"
        ));
        assert_eq!(
            out,
            "Server returned non-2xx status code: 502 Bad Gateway: (response body withheld)"
        );
        let out =
            redact_s3_text("Server returned non-2xx status code: 500 Internal Server Error: ");
        assert_eq!(
            out,
            "Server returned non-2xx status code: 500 Internal Server Error"
        );
        let out = redact_s3_text(&format!(
            "Got invalid error response: {{\"token\":\"{TOKEN}\"}}"
        ));
        assert_eq!(out, "Got invalid error response: (response body withheld)");
    }

    #[test]
    fn redact_cuts_tokens_and_signatures_from_urls_and_headers() {
        for text in [
            format!("GET https://b/x?X-Amz-Security-Token={TOKEN}&X-Amz-Signature=abc123 failed"),
            format!("header x-amz-security-token: {TOKEN} sent"),
            format!("header X-AMZ-SECURITY-TOKEN:{TOKEN}"),
            format!("Authorization: AWS4-HMAC-SHA256 Credential=A/x, Signature={TOKEN}"),
        ] {
            let out = redact_s3_text(&text);
            assert!(!out.contains(TOKEN), "{text} -> {out}");
            assert!(!out.contains("abc123"), "{text} -> {out}");
            assert!(out.contains("[redacted]"), "{out}");
        }
    }

    #[test]
    fn redact_leaves_ordinary_text_alone() {
        for text in [
            "SignatureDoesNotMatch",
            "bucket trovato-files in eu-south-1: connection refused",
            "città: è già",
            "",
        ] {
            assert_eq!(redact_s3_text(text), text);
        }
    }
}
