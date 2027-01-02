//! File management service.
//!
//! Handles file uploads, metadata storage, and cleanup.

use crate::tenant_scope::scoped_sql as tenant_scoped;
use std::collections::HashMap;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, PgPool};
use tracing::{debug, info, warn};
use uuid::Uuid;

use super::limits::{
    DEFAULT_UPLOAD_MAX_FILE_SIZE, UPLOAD_LIMITS_KEY, UploadLimitSummary, UploadLimits,
    body_limit_for, format_size,
};
use super::metadata::{self, MetadataPolicy};
use super::storage::FileStorage;
use crate::models::site_config::{FILE_METADATA_KEEP_LOCATION_KEY, FILE_METADATA_POLICY_KEY};
use crate::services::file_scan::{FileScanService, ScanFile, ScanRecord};

/// The one table from filename extension to MIME type. Upload refuses a name
/// whose extension does not map to the file's validated type; serving uses it
/// only for a path with no `file_managed` row (a managed file is served with
/// its stored type). Every type here is in [`ALLOWED_MIME_TYPES`], and SVG is
/// in neither.
pub const EXTENSION_MIME_TYPES: &[(&str, &str)] = &[
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("png", "image/png"),
    ("gif", "image/gif"),
    ("webp", "image/webp"),
    ("pdf", "application/pdf"),
    ("doc", "application/msword"),
    (
        "docx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ),
    ("odt", ODT_MIME),
    ("xls", "application/vnd.ms-excel"),
    (
        "xlsx",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    ),
    ("txt", "text/plain"),
    ("csv", "text/csv"),
    ("zip", "application/zip"),
    ("gz", "application/gzip"),
    ("gzip", "application/gzip"),
];

/// The MIME type [`EXTENSION_MIME_TYPES`] gives `filename`'s extension.
pub fn mime_for_filename(filename: &str) -> Option<&'static str> {
    let (_, ext) = filename.rsplit_once('.')?;
    let ext = ext.to_ascii_lowercase();
    EXTENSION_MIME_TYPES
        .iter()
        .find(|(e, _)| *e == ext)
        .map(|(_, mime)| *mime)
}

/// The type an upload is stored under: the multipart part's declared
/// `Content-Type`, or the one [`mime_for_filename`] gives its name, or
/// `application/octet-stream` when neither says. [`FileService::validate_file`]
/// is the check that answers for whether this guess is accepted — this just
/// picks what gets checked.
pub fn resolve_mime_type(content_type: Option<&str>, filename: &str) -> String {
    content_type
        .map(str::to_string)
        .or_else(|| mime_for_filename(filename).map(str::to_string))
        .unwrap_or_else(|| "application/octet-stream".to_string())
}

/// Why an upload was refused: the file, not the server, was at fault. The
/// upload routes answer 413 or 415 with the message; any other error from
/// [`FileService::upload`] is a server error.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadRejected {
    /// Larger than the limit that applies to the uploader and the file ([`FileService::upload_limit`]).
    TooLarge(String),
    /// A type outside the allowlist, content that is not the declared type, or
    /// a filename extension that disagrees with it.
    Type(String),
    /// A scanner the operator chose found malware in it (`file.scan` slot).
    Infected(String),
    /// It could not be scanned and the operator's policy refuses what cannot
    /// be scanned (a scanner error, or no scanner able to take its size).
    NotScanned(String),
}

impl std::fmt::Display for UploadRejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge(m) | Self::Type(m) | Self::Infected(m) | Self::NotScanned(m) => {
                f.write_str(m)
            }
        }
    }
}

impl std::error::Error for UploadRejected {}

/// OpenDocument text (`.odt`), allowed for upload by B297c.
pub const ODT_MIME: &str = "application/vnd.oasis.opendocument.text";

/// Allowed MIME types for upload.
pub const ALLOWED_MIME_TYPES: &[&str] = &[
    // Images (SVG excluded: XML-based format enables stored XSS)
    "image/jpeg",
    "image/png",
    "image/gif",
    "image/webp",
    // Documents
    "application/pdf",
    "application/msword",
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
    ODT_MIME,
    "application/vnd.ms-excel",
    "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
    "text/plain",
    "text/csv",
    // Archives
    "application/zip",
    "application/gzip",
];

/// The one table from an allowed MIME type to its file type group, the unit an
/// administrator sets a size limit for (`image`, `document`, `archive`,
/// `text`; [`super::limits::TYPE_GROUPS`]). Every entry of
/// [`ALLOWED_MIME_TYPES`] is here: a unit test fails when one is added to
/// one table and not the other.
pub const MIME_TYPE_GROUPS: &[(&str, &str)] = &[
    ("image/jpeg", "image"),
    ("image/png", "image"),
    ("image/gif", "image"),
    ("image/webp", "image"),
    ("application/pdf", "document"),
    ("application/msword", "document"),
    (
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "document",
    ),
    (ODT_MIME, "document"),
    ("application/vnd.ms-excel", "document"),
    (
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "document",
    ),
    ("text/plain", "text"),
    ("text/csv", "text"),
    ("application/zip", "archive"),
    ("application/gzip", "archive"),
];

/// The file type group of `mime`, `None` for a type that is not allowed.
pub fn mime_type_group(mime: &str) -> Option<&'static str> {
    MIME_TYPE_GROUPS
        .iter()
        .find(|(m, _)| *m == mime)
        .map(|(_, group)| *group)
}

/// Whether `viewer` administers files: an administrator, or a holder of
/// `access files` or `administer files`. Such a viewer lists every file
/// ([`MediaScope::All`]) and is served every file
/// ([`crate::content::ItemService::file_access`]), as the admin file screens
/// already show them every file (B437).
pub fn administers_files(viewer: &crate::tap::UserContext) -> bool {
    viewer.is_admin() || viewer.can("access files") || viewer.can("administer files")
}

/// Which files a media listing may include.
#[derive(Debug, Clone)]
pub enum MediaScope {
    /// Every file: for viewers who administer files, and administrators.
    All,
    /// What one viewer may see (B437): the files they uploaded, and the files
    /// of the media items they may view (BG15 part 6a, `access::files`):
    /// their own, every one for a viewer who sees all media, and those an item
    /// they may view uses. An item is decided by the rule the
    /// item check and search use ([`crate::access::sql::site_rule_sql`], the
    /// group predicate, and the plugins' `tap_item_access` answers on the
    /// rows they may decide) over the request's stages.
    ///
    /// The plugins are asked about at most
    /// [`crate::search::PLUGIN_REGION_LIMIT`] rows per request. Past that, a
    /// file whose only visible item is one a plugin decides is left out of
    /// the listing, though it is still served
    /// ([`crate::content::ItemService::file_access`] asks the plugins per
    /// file).
    VisibleTo(MediaViewer),
}

/// What [`MediaScope::VisibleTo`] needs, built once per request by
/// [`crate::content::ItemService::media_viewer`].
#[derive(Debug, Clone)]
pub struct MediaViewer {
    /// The viewer's id, bound at `$1`.
    viewer_id: Uuid,
    /// The stages an item using a file may be on, bound at `$2`.
    stage_ids: Vec<Uuid>,
    /// The predicate over `file_managed`, reading `$1` and `$2`.
    clause: String,
}

impl MediaViewer {
    /// The media rule for `viewer` on `stage_ids`, given the item rule
    /// search would use for them: the query builder's escaped output over the
    /// `item` row, which must read the viewer's id at `$1`.
    pub(crate) fn new(
        viewer: &crate::access::ViewerFacts,
        stage_ids: Vec<Uuid>,
        item_rule: &str,
    ) -> Self {
        use crate::access::files::{Reading, SourceRule, held_by_others};
        const FILE: &str = "file_managed";

        // Only a listing of a stage can list a file that waits on one.
        let live = crate::models::stage::LIVE_STAGE_ID;
        let reading = if stage_ids.iter().any(|stage| *stage != live) {
            Reading::Stage
        } else {
            Reading::Live
        };
        let rule = SourceRule::listing(item_rule, "item.stage_id = ANY($2)", reading);
        let signed_in = viewer.signed_in_person();
        let owned = if crate::access::media::sees_all_media(viewer) {
            "TRUE".to_string()
        } else {
            let theirs = if signed_in {
                "EXISTS (SELECT 1 FROM item m WHERE m.id = file_managed.media_id \
                 AND m.tenant_id = file_managed.tenant_id AND m.author_id = $1) OR "
            } else {
                ""
            };
            let theirs_too = if signed_in {
                "h.author_id = $1 OR "
            } else {
                ""
            };
            format!(
                "({theirs}{used} OR EXISTS ({held} SELECT 1 FROM held h WHERE {theirs_too}{holder_used}))",
                used = rule.uses("file_managed.media_id", FILE),
                held = held_by_others(FILE, reading),
                holder_used = rule.uses("h.id", FILE),
            )
        };
        let clause = format!(
            " AND (file_managed.media_stage_id IS NULL OR file_managed.media_stage_id = ANY($2)) \
             AND (file_managed.owner_id = $1 \
             OR (file_managed.media_id IS NOT NULL AND {owned}))",
        );
        Self {
            viewer_id: viewer.id,
            stage_ids,
            clause,
        }
    }

    /// The predicate over `file_managed`, binding the viewer's id at `$1` and
    /// the stage list at `$2`.
    fn clause(&self) -> &str {
        &self.clause
    }
}

/// A value [`media_filters`] binds, in its placeholder's order.
enum MediaBind {
    Id(Uuid),
    Ids(Vec<Uuid>),
    Small(i16),
    Text(String),
}

/// Bind `binds` to `query`, one of sqlx's query builders, in order.
macro_rules! bind_media {
    ($query:expr, $binds:expr) => {{
        let mut query = $query;
        for bind in $binds {
            query = match bind {
                MediaBind::Id(id) => query.bind(id),
                MediaBind::Ids(ids) => query.bind(ids),
                MediaBind::Small(n) => query.bind(n),
                MediaBind::Text(text) => query.bind(text),
            };
        }
        query
    }};
}

/// A `LIKE` pattern that matches `text` literally, between `before` and
/// `after`.
fn like_literal(before: &str, text: &str, after: &str) -> String {
    format!(
        "{before}{}{after}",
        text.replace('%', "\\%").replace('_', "\\_")
    )
}

/// The `WHERE` of the media statements after `/*TENANT*/`, the next free
/// placeholder, and the values its placeholders bind, in order. A
/// [`MediaScope::VisibleTo`] binds `$1` and `$2` before the filters.
fn media_filters(
    status: Option<FileStatus>,
    mime_prefix: Option<&str>,
    search: Option<&str>,
    scope: &MediaScope,
) -> (String, u8, Vec<MediaBind>) {
    let mut sql = String::new();
    let mut binds = Vec::new();
    let mut param_idx: u8 = 1;
    if let MediaScope::VisibleTo(viewer) = scope {
        sql.push_str(viewer.clause());
        binds.push(MediaBind::Id(viewer.viewer_id));
        binds.push(MediaBind::Ids(viewer.stage_ids.clone()));
        param_idx = 3;
    }
    if let Some(status) = status {
        sql.push_str(&format!(" AND status = ${param_idx}"));
        binds.push(MediaBind::Small(status as i16));
        param_idx += 1;
    }
    if let Some(prefix) = mime_prefix {
        sql.push_str(&format!(" AND filemime LIKE ${param_idx}"));
        binds.push(MediaBind::Text(like_literal("", prefix, "%")));
        param_idx += 1;
    }
    if let Some(search) = search {
        sql.push_str(&format!(" AND filename ILIKE ${param_idx}"));
        binds.push(MediaBind::Text(like_literal("%", search, "%")));
        param_idx += 1;
    }
    (sql, param_idx, binds)
}

/// How the browse API orders files.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BrowseSort {
    /// Newest first.
    #[default]
    Newest,
    /// Oldest first.
    Oldest,
    /// By file name.
    Name,
    /// Largest first.
    Size,
}

impl BrowseSort {
    /// The sort an address names; newest for anything else.
    pub fn of_word(word: &str) -> Self {
        match word {
            "oldest" => Self::Oldest,
            "name" => Self::Name,
            "size" => Self::Size,
            _ => Self::Newest,
        }
    }

    /// The column it sorts by.
    const fn key(self) -> &'static str {
        match self {
            Self::Newest | Self::Oldest => "created",
            Self::Name => "filename",
            Self::Size => "filesize",
        }
    }

    /// Whether the largest key comes first.
    const fn descending(self) -> bool {
        matches!(self, Self::Newest | Self::Size)
    }
}

/// The value a file is sorted by in the browse API.
#[derive(Debug, Clone, PartialEq, Eq)]
enum BrowseKey {
    Number(i64),
    Name(String),
}

/// A file's place in a [`BrowseSort`]: its key and its id. In an address it
/// is the id, a dot, and the key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrowseCursor {
    id: Uuid,
    key: BrowseKey,
}

impl BrowseCursor {
    /// The place `token` names in `sort`; `None` for anything else.
    pub fn parse(sort: BrowseSort, token: &str) -> Option<Self> {
        let (id, key) = token.split_once('.')?;
        let id = Uuid::parse_str(id).ok()?;
        let key = match sort {
            // Postgres refuses a NUL in text, and no file name holds one.
            BrowseSort::Name => {
                BrowseKey::Name(Some(key).filter(|k| !k.contains('\0'))?.to_string())
            }
            _ => BrowseKey::Number(key.parse().ok()?),
        };
        Some(Self { id, key })
    }

    /// The place of `file` in `sort`.
    fn of(sort: BrowseSort, file: &FileInfo) -> Self {
        let key = match sort {
            BrowseSort::Newest | BrowseSort::Oldest => BrowseKey::Number(file.created),
            BrowseSort::Name => BrowseKey::Name(file.filename.clone()),
            BrowseSort::Size => BrowseKey::Number(file.filesize),
        };
        Self { id: file.id, key }
    }

    /// The cursor as an address carries it, before percent encoding.
    pub fn token(&self) -> String {
        match &self.key {
            BrowseKey::Number(n) => format!("{}.{n}", self.id),
            BrowseKey::Name(name) => format!("{}.{name}", self.id),
        }
    }
}

/// One file the browse API lists, with what the media item that owns it says.
#[derive(Debug, Clone)]
pub struct BrowsedFile {
    /// The file.
    pub file: FileInfo,
    /// The media item that owns it, when one does.
    pub media_id: Option<Uuid>,
    /// That media item's type.
    pub media_type: Option<String>,
    /// What it says its picture shows: its words, `""` when it is marked
    /// decorative, `None` when nobody has said
    /// (as `content::media::alt_sql` reads it).
    pub alt: Option<String>,
    /// Whether it is marked decorative.
    pub decorative: bool,
}

/// File status.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(i16)]
pub enum FileStatus {
    /// Temporary file, not yet attached to content.
    Temporary = 0,
    /// Permanent file, attached to content.
    Permanent = 1,
}

impl From<i16> for FileStatus {
    fn from(v: i16) -> Self {
        match v {
            1 => FileStatus::Permanent,
            _ => FileStatus::Temporary,
        }
    }
}

/// File metadata from database.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileInfo {
    pub id: Uuid,
    pub owner_id: Uuid,
    pub filename: String,
    pub uri: String,
    pub filemime: String,
    pub filesize: i64,
    pub status: FileStatus,
    pub created: i64,
    pub changed: i64,
}

/// Database row for file.
#[derive(sqlx::FromRow)]
struct FileRow {
    id: Uuid,
    owner_id: Uuid,
    filename: String,
    uri: String,
    filemime: String,
    filesize: i64,
    status: i16,
    created: i64,
    changed: i64,
}

impl From<FileRow> for FileInfo {
    fn from(row: FileRow) -> Self {
        Self {
            id: row.id,
            owner_id: row.owner_id,
            filename: row.filename,
            uri: row.uri,
            filemime: row.filemime,
            filesize: row.filesize,
            status: FileStatus::from(row.status),
            created: row.created,
            changed: row.changed,
        }
    }
}

/// A file for [`FileService::store`].
#[derive(Debug, Clone, Copy)]
pub struct StoreFile<'a> {
    /// The `file_managed` id: new for an upload, declared by a config set.
    pub id: Uuid,
    /// The uploader; the anonymous user (nil) for a config import.
    pub owner_id: Uuid,
    /// The file's name as users see it.
    pub filename: &'a str,
    /// The declared type, checked against the content and the name.
    pub mime_type: &'a str,
    /// The bytes.
    pub data: &'a [u8],
    /// `Temporary` for an upload, `Permanent` for a config import.
    pub status: FileStatus,
    /// Tenant scoping for the storage URI.
    pub tenant_id: Option<Uuid>,
    /// Which metadata policy applies to an image.
    pub metadata: MetadataChoice,
}

/// Where a config import asks a new file to be stored and served (S16): the
/// storage URI and public path its export carried, already placed under the
/// target site's prefix ([`crate::file::prefix::rebase_key`]). `None` for
/// either is a new URI, or no public path, as an upload gets.
#[derive(Debug, Clone, Copy, Default)]
pub struct KeptPlace<'a> {
    /// The storage URI, `local://...`.
    pub uri: Option<&'a str>,
    /// The `/files/...` address, `file_managed.public_path`.
    pub public_path: Option<&'a str>,
}

/// How an upload chooses what happens to the metadata of an image.
///
/// One variant until the per upload choice exists: the site setting decides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataChoice {
    /// The site setting (`file_metadata_policy`, `file_metadata_keep_location`).
    SiteDefault,
}

/// File upload result.
#[derive(Debug, Clone, Serialize)]
pub struct UploadResult {
    pub id: Uuid,
    pub filename: String,
    pub uri: String,
    pub url: String,
    pub size: i64,
    pub mime_type: String,
}

/// File service for managing uploads.
pub struct FileService {
    pool: PgPool,
    storage: Arc<dyn FileStorage>,
    /// The largest upload this process accepts (`UPLOAD_MAX_FILE_SIZE`).
    upload_ceiling: u64,
    /// The `file.scan` slot, set once at startup; unset, every file is clean.
    scanner: std::sync::OnceLock<Arc<FileScanService>>,
    /// Set when the operator chose a plugin scanner but this process loads no
    /// plugins (the config CLI): every store is then refused rather than
    /// recorded as scanned.
    scan_unavailable: bool,
    /// Queued objects this process looked for and its store did not hold, with
    /// the time it looked. Kept here, never in the shared queue, so a process
    /// with another store does not put off the one that has the object.
    not_held: std::sync::Mutex<std::collections::HashMap<String, std::time::Instant>>,
    /// Whether this is a `host` mode install, where a site's files, and the
    /// derivatives of them, are under the site's prefix (hosted tenancy S16).
    /// Elsewhere a key is never read as under a prefix, whatever its first
    /// segment.
    hosted: bool,
}

/// How long a process waits before it looks again for a queued object its store
/// did not hold.
const LOOK_AGAIN_AFTER: std::time::Duration = std::time::Duration::from_secs(24 * 60 * 60);

/// Whose style tree the stale version sweep reads next on a `host` mode
/// install: the next site after the one read last that has files, in id order
/// and round again, with the network's own tree in the main site's place (`$1`).
/// Found by one probe of the files' index on their site, so sites without files
/// cost nothing. Read and moved in one statement, in the `background_turn` row
/// every server shares, and moved before the tree is read, so a tree that cannot
/// be listed does not keep the others from their turn.
pub const NEXT_SWEEP_SQL: &str = "\
    WITH last AS ( \
        SELECT COALESCE((SELECT cursor FROM background_turn WHERE resource = 'derivative_sweep'), \
                        '00000000-0000-0000-0000-000000000000'::uuid) AS id \
    ) \
    INSERT INTO background_turn (resource, cursor) \
    SELECT 'derivative_sweep', COALESCE( \
        LEAST((SELECT f.tenant_id FROM file_managed f WHERE f.tenant_id > last.id \
                ORDER BY f.tenant_id LIMIT 1), \
              CASE WHEN $1 > last.id THEN $1 END), \
        LEAST((SELECT f.tenant_id FROM file_managed f ORDER BY f.tenant_id LIMIT 1), $1)) \
      FROM last \
    ON CONFLICT (resource) DO UPDATE SET cursor = EXCLUDED.cursor, updated = now() \
    RETURNING cursor";

/// The first key of the advisory lock that reserves a kept storage URI for a
/// config import ([`FileService::store_checked`]); the second is the URI's
/// hash.
const KEPT_URI_LOCK: i32 = 0x5160_0001;

/// The `site_config` key holding the store the site's servers keep files in, as
/// [`FileService::record_site_store`] writes it.
pub const FILE_STORE_KEY: &str = "file_store";

impl FileService {
    /// Create a new file service, with the default upload ceiling (10 MiB).
    pub fn new(pool: PgPool, storage: Arc<dyn FileStorage>) -> Self {
        Self {
            pool,
            storage,
            upload_ceiling: DEFAULT_UPLOAD_MAX_FILE_SIZE,
            scanner: std::sync::OnceLock::new(),
            scan_unavailable: false,
            not_held: std::sync::Mutex::default(),
            hosted: false,
        }
    }

    /// Give the service the `file.scan` slot. Set once at startup, before the
    /// first store; a second call is ignored.
    pub fn set_scanner(&self, scanner: Arc<FileScanService>) {
        let _ = self.scanner.set(scanner);
    }

    /// The one scan: every file the service stores, and every file `trovato
    /// import` registers, passes through here before it is visible. With no
    /// scanner set, or only the built in provider chosen, the file is clean.
    ///
    /// # Errors
    ///
    /// An [`UploadRejected`] when the file is refused ([`FileScanService::scan`]).
    pub async fn scan(
        &self,
        owner_id: Uuid,
        filename: &str,
        mime_type: &str,
        data: &[u8],
    ) -> Result<ScanRecord> {
        match self.scanner.get() {
            Some(scanner) => {
                scanner
                    .scan(ScanFile {
                        filename,
                        content_type: mime_type,
                        data,
                        owner_id,
                    })
                    .await
            }
            None if self.scan_unavailable => Err(UploadRejected::NotScanned(
                "The file could not be scanned: SLOT_FILE_SCAN names a plugin scanner, which \
                 only the running server loads. Add the file through the server."
                    .into(),
            )
            .into()),
            None => Ok(ScanRecord::builtin()),
        }
    }

    /// The same service for a process that cannot run plugin scanners although
    /// the operator chose some: with no scanner set, every scan is refused.
    #[must_use]
    pub fn with_scan_unavailable(mut self, unavailable: bool) -> Self {
        self.scan_unavailable = unavailable;
        self
    }

    /// The same service for a `host` mode install (`hosted`), where a site's
    /// derivatives are under its prefix ([`Self::hosted`]).
    #[must_use]
    pub fn with_hosted(mut self, hosted: bool) -> Self {
        self.hosted = hosted;
        self
    }

    /// Whether this is a `host` mode install: a site's files, and the
    /// derivatives made of them, are under the site's prefix (hosted tenancy
    /// S16).
    pub fn hosted(&self) -> bool {
        self.hosted
    }

    /// The same service with `ceiling` bytes as the largest upload it accepts.
    #[must_use]
    pub fn with_upload_ceiling(mut self, ceiling: u64) -> Self {
        self.upload_ceiling = ceiling;
        self
    }

    /// The largest upload this process accepts: no limit an administrator sets
    /// can raise the limit above it.
    pub fn upload_ceiling(&self) -> u64 {
        self.upload_ceiling
    }

    /// The request body limit of the upload routes: the ceiling plus room for
    /// the multipart boundaries and part headers, so a file at the ceiling
    /// reaches this service's own size check, which is the one that answers.
    pub fn upload_body_limit(&self) -> usize {
        body_limit_for(self.upload_ceiling)
    }

    /// The largest file `owner_id` may upload of type `mime`: the largest limit
    /// among the owner's roles that have one, or the site wide limit, then
    /// capped by the limit of `mime`'s type group and by the ceiling. The
    /// anonymous user holds the `anonymous user` role, everyone else
    /// `authenticated user` and the roles assigned to them.
    ///
    /// A failure to read the limits answers with the ceiling, so a form can
    /// still show a number; [`Self::store`] reads them with
    /// [`Self::try_upload_limit`] and refuses the upload instead.
    pub async fn upload_limit(&self, owner_id: Uuid, mime: &str) -> u64 {
        match self.try_upload_limit(owner_id, mime).await {
            Ok(limit) => limit,
            Err(error) => {
                warn!(%error, "failed to read the upload limits");
                self.upload_ceiling
            }
        }
    }

    /// [`Self::upload_limit`], with a failure to read the limits as an error.
    pub async fn try_upload_limit(&self, owner_id: Uuid, mime: &str) -> Result<u64> {
        let mut conn = self
            .pool
            .acquire()
            .await
            .context("no database connection")?;
        self.upload_limit_in(&mut conn, owner_id, mime).await
    }

    /// [`Self::try_upload_limit`] on `conn`, so a caller inside a transaction
    /// sees the roles it has not yet committed.
    pub async fn upload_limit_in(
        &self,
        conn: &mut sqlx::PgConnection,
        owner_id: Uuid,
        mime: &str,
    ) -> Result<u64> {
        let (limits, roles) = self.limits_and_roles(conn, owner_id).await?;
        Ok(limits.limit_for(&roles, mime_type_group(mime), self.upload_ceiling))
    }

    /// What `owner_id` may upload, for a form to show: the limit that applies
    /// to a file of any type, and the lower ones of the types a limit caps.
    pub async fn upload_limit_summary(&self, owner_id: Uuid) -> Result<UploadLimitSummary> {
        let mut conn = self
            .pool
            .acquire()
            .await
            .context("no database connection")?;
        let (limits, roles) = self.limits_and_roles(&mut conn, owner_id).await?;
        // The widget's number is the largest file any allowed type can reach,
        // so it is never a size every allowed type is capped below.
        let per_mime: Vec<(&str, u64)> = MIME_TYPE_GROUPS
            .iter()
            .map(|(mime, group)| {
                (
                    *mime,
                    limits.limit_for(&roles, Some(group), self.upload_ceiling),
                )
            })
            .collect();
        let max = per_mime
            .iter()
            .map(|(_, limit)| *limit)
            .max()
            .unwrap_or_else(|| limits.limit_for(&roles, None, self.upload_ceiling));
        let by_mime = per_mime
            .into_iter()
            .filter(|(_, limit)| *limit < max)
            .map(|(mime, limit)| (mime.to_string(), limit))
            .collect();
        Ok(UploadLimitSummary { max, by_mime })
    }

    /// The site's limits and the names of `owner_id`'s roles: the roles
    /// assigned to them and the one every anonymous or signed in user holds.
    async fn limits_and_roles(
        &self,
        conn: &mut sqlx::PgConnection,
        owner_id: Uuid,
    ) -> Result<(UploadLimits, Vec<String>)> {
        use crate::models::role::well_known::{ANONYMOUS_MACHINE_NAME, AUTHENTICATED_MACHINE_NAME};
        let setting: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT value FROM site_config WHERE tenant_id = $1 AND key = $2")
                .bind(crate::models::tenant::DEFAULT_TENANT_ID)
                .bind(UPLOAD_LIMITS_KEY)
                .fetch_optional(&mut *conn)
                .await
                .context("failed to read the upload limits")?;
        let limits = setting
            .as_ref()
            .map(UploadLimits::from_value)
            .unwrap_or_default();
        if limits.sets_nothing() {
            return Ok((limits, Vec::new()));
        }
        // The roles assigned to them, and the one every visitor or signed in
        // account holds, in one statement: an owner with no account row, or
        // the anonymous marker row, is a visitor who is not signed in.
        let roles: Vec<String> = sqlx::query_scalar(
            "SELECT r.machine_name FROM roles r JOIN user_roles ur ON ur.role_id = r.id \
             WHERE ur.user_id = $1 \
             UNION ALL \
             SELECT CASE WHEN EXISTS (SELECT 1 FROM users u WHERE u.id = $1 \
                                        AND u.service_kind IS DISTINCT FROM 'anonymous') \
                    THEN $2 ELSE $3 END",
        )
        .bind(owner_id)
        .bind(AUTHENTICATED_MACHINE_NAME)
        .bind(ANONYMOUS_MACHINE_NAME)
        .fetch_all(&mut *conn)
        .await
        .context("failed to read the uploader's roles")?;
        Ok((limits, roles))
    }

    /// The storage's local directory, if it is one ([`FileStorage::local_dir`]).
    pub fn local_dir(&self) -> Option<&std::path::Path> {
        self.storage.local_dir()
    }

    /// Whether `uri`, which has no `file_managed` row of its own, may still
    /// name a managed file in this store: on a directory, when a row's URI
    /// differs from it only in letter case. A case-insensitive file system
    /// (macOS, Windows) reads both spellings as the same file, so the other
    /// spelling must get that file's access check, never be served as an
    /// unmanaged file. An object store's keys are exact, so there it never does.
    pub async fn is_other_spelling_of_managed(&self, uri: &str) -> Result<bool> {
        let local = self.storage.local_dir().is_some();
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pending_file_erasure
                            WHERE uri = $1 OR ($2 AND lower(uri) = lower($1)))
                 OR ($2 AND EXISTS (SELECT 1 FROM file_managed
                                     WHERE lower(uri) = lower($1) AND uri <> $1))",
        )
        .bind(uri)
        .bind(local)
        .fetch_one(&self.pool)
        .await
        .context("failed to look up other spellings of a file")
    }

    /// Upload a file (default tenant — no tenant prefix in URI).
    ///
    /// Validates size and MIME type, stores the file, and creates a database record.
    /// File is created with temporary status until attached to content.
    pub async fn upload(
        &self,
        owner_id: Uuid,
        filename: &str,
        mime_type: &str,
        data: &[u8],
    ) -> Result<UploadResult> {
        self.upload_for_tenant(
            owner_id,
            filename,
            mime_type,
            data,
            Some(crate::tenant_scope::write_tenant()),
        )
        .await
    }

    /// Upload a file with optional tenant scoping.
    ///
    /// When `tenant_id` is `Some` and not the default tenant, the storage
    /// URI includes a tenant prefix: `local://{tenant}/{YYYY}/{MM}/{uuid}_{name}`.
    /// When `None` or `DEFAULT_TENANT_ID`, the URI uses the original format
    /// without a tenant prefix (backward compatible).
    ///
    /// A new id and `Temporary` status: the file is promoted when an item
    /// references it.
    pub async fn upload_for_tenant(
        &self,
        owner_id: Uuid,
        filename: &str,
        mime_type: &str,
        data: &[u8],
        tenant_id: Option<Uuid>,
    ) -> Result<UploadResult> {
        self.store(StoreFile {
            id: Uuid::now_v7(),
            owner_id,
            filename,
            mime_type,
            data,
            status: FileStatus::Temporary,
            tenant_id,
            metadata: MetadataChoice::SiteDefault,
        })
        .await
    }

    /// The metadata policy in force for `choice`, from the site settings. Both
    /// settings are read in one statement, once per store call, so an upload
    /// sees the pair one save wrote. A failed read fails the upload: it never
    /// falls back to a policy the site did not choose.
    async fn metadata_policy(&self, choice: MetadataChoice) -> Result<MetadataPolicy> {
        match choice {
            MetadataChoice::SiteDefault => {
                let rows = sqlx::query_as::<_, (String, serde_json::Value)>(
                    "SELECT key, value FROM site_config WHERE tenant_id = $1 AND key = ANY($2)",
                )
                .bind(crate::models::tenant::DEFAULT_TENANT_ID)
                .bind(vec![
                    FILE_METADATA_POLICY_KEY.to_string(),
                    FILE_METADATA_KEEP_LOCATION_KEY.to_string(),
                ])
                .fetch_all(&self.pool)
                .await
                .context("failed to read the image metadata settings")?;
                let value = |key: &str| rows.iter().find(|(k, _)| k == key).map(|(_, v)| v);
                let keep_location = value(FILE_METADATA_KEEP_LOCATION_KEY)
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                Ok(MetadataPolicy::from_settings(
                    value(FILE_METADATA_POLICY_KEY).and_then(|v| v.as_str()),
                    keep_location,
                ))
            }
        }
    }

    /// The bytes of an image with its metadata removed as the policy says, or
    /// `None` when `file` is not an image or the policy keeps the bytes as
    /// they are. The result is checked again as the declared type: a stripper
    /// that produced something else is a refusal, never a stored file.
    async fn strip_metadata(&self, file: &StoreFile<'_>) -> Result<Option<Vec<u8>>> {
        if !file.mime_type.starts_with("image/") {
            return Ok(None);
        }
        let policy = self.metadata_policy(file.metadata).await?;
        if policy == MetadataPolicy::KeepAll {
            // Kept as uploaded, but a malformed image is still refused.
            metadata::validate(file.mime_type, file.data)?;
            return Ok(None);
        }
        let stripped = metadata::strip(file.mime_type, file.data, policy)?;
        Self::validate_file(file.filename, file.mime_type, &stripped)?;
        Ok(Some(stripped))
    }

    /// Refuse `size` bytes when they exceed `limit`: the one size check, with
    /// the message every upload path answers 413 with.
    pub fn check_size(size: usize, limit: u64) -> Result<()> {
        if size as u64 > limit {
            return Err(UploadRejected::TooLarge(format!(
                "File too large: {size} bytes (max {})",
                format_size(limit)
            ))
            .into());
        }
        Ok(())
    }

    /// Check a file before it is stored: the type allowlist, the content's
    /// magic bytes against the declared type, and the filename's extension
    /// against that same type. Not the size, which depends on who uploads
    /// ([`Self::check_size`]). The one copy of these checks: [`Self::store`]
    /// runs it, and config import runs it while validating a set, before
    /// anything is written. A failure is an [`UploadRejected`].
    pub fn validate_file(filename: &str, mime_type: &str, data: &[u8]) -> Result<()> {
        if !ALLOWED_MIME_TYPES.contains(&mime_type) {
            return Err(UploadRejected::Type(format!("File type not allowed: {mime_type}")).into());
        }

        // The content must be what it is declared to be (magic byte check),
        // so an executable cannot be stored as an image.
        validate_magic_bytes(data, mime_type)
            .map_err(|e| UploadRejected::Type(format!("{e:#}")))?;

        // The name's extension must say the same thing as the content: a
        // browser picks a handler from the extension once the file is
        // downloaded, so a PNG named `x.svg` is not a PNG to anyone.
        if mime_for_filename(filename) != Some(mime_type) {
            return Err(UploadRejected::Type(format!(
                "The file name's extension does not match its type ({mime_type})"
            ))
            .into());
        }
        Ok(())
    }

    /// Validate a file ([`Self::check_size`] against the limit that applies to
    /// its owner and type, then [`Self::validate_file`]), write it to storage
    /// and upsert its `file_managed` row under the caller's id and status.
    /// Upload passes a new id and `Temporary`; config import passes the id its
    /// set declares and `Permanent`, through [`Self::store_within_ceiling`].
    ///
    /// Storing an id that already exists keeps its storage URI, rewrites the
    /// bytes only when they changed (removing the derivatives made of the old
    /// ones), and touches the row only when something in it changed, so re-importing an unchanged config set changes nothing.
    pub async fn store(&self, file: StoreFile<'_>) -> Result<UploadResult> {
        let limit = self.try_upload_limit(file.owner_id, file.mime_type).await?;
        Self::check_size(file.data.len(), limit)?;
        self.store_checked(file, KeptPlace::default()).await
    }

    /// [`Self::store`] for config import, which has no acting user: the size
    /// is held to the ceiling only, not to the limits of the roles the
    /// file's owner happens to hold.
    pub async fn store_within_ceiling(&self, file: StoreFile<'_>) -> Result<UploadResult> {
        self.store_within_ceiling_at(file, KeptPlace::default())
            .await
    }

    /// [`Self::store_within_ceiling`] keeping the place a config export
    /// carried (S16): a new file is stored at `place.uri` and served at
    /// `place.public_path` when nothing else holds either, and at a new URI
    /// with no public path otherwise. A file already stored keeps its own.
    pub async fn store_within_ceiling_at(
        &self,
        file: StoreFile<'_>,
        place: KeptPlace<'_>,
    ) -> Result<UploadResult> {
        Self::check_size(file.data.len(), self.upload_ceiling)?;
        self.store_checked(file, place).await
    }

    /// [`Self::store_placed`], with a kept URI reserved for the whole of it:
    /// two config imports keeping one URI take turns, so the second finds the
    /// first's row and takes a new URI, and neither writes over, or on a
    /// failure removes, the other's object. The reservation is a transaction
    /// level advisory lock on the URI, case-blind, released when the store
    /// ends either way. An upload, with no kept URI, takes none.
    async fn store_checked(
        &self,
        file: StoreFile<'_>,
        place: KeptPlace<'_>,
    ) -> Result<UploadResult> {
        let Some(uri) = place.uri else {
            return self.store_placed(file, place).await;
        };
        let mut reservation = self
            .pool
            .begin()
            .await
            .context("failed to reserve a kept storage URI")?;
        sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext(lower($2)))")
            .bind(KEPT_URI_LOCK)
            .bind(uri)
            .execute(&mut *reservation)
            .await
            .context("failed to reserve a kept storage URI")?;
        let stored = self.store_placed(file, place).await;
        if let Err(e) = reservation.commit().await {
            warn!(error = %format!("{e:#}"), uri = %uri, "failed to release a kept storage URI's reservation");
        }
        stored
    }

    /// Store `file`, at `place` when it is new and its URI is free.
    async fn store_placed(
        &self,
        file: StoreFile<'_>,
        place: KeptPlace<'_>,
    ) -> Result<UploadResult> {
        Self::validate_file(file.filename, file.mime_type, file.data)?;

        // The one place metadata is removed: whatever the caller, an image is
        // stored as the site setting says. Everything below (the byte
        // comparison, the write, the row's size) sees the stripped bytes.
        let stripped = self.strip_metadata(&file).await?;
        let file = StoreFile {
            data: stripped.as_deref().unwrap_or(file.data),
            ..file
        };

        // The one scan: on the bytes that will be stored (after stripping), after
        // the size check, before anything is written or visible.
        let scanned = self
            .scan(file.owner_id, file.filename, file.mime_type, file.data)
            .await?;

        // Only this site's own row counts: an id held by another site's file
        // is neither read nor overwritten.
        // Outside a site scope (config import) the row is found on whatever
        // site holds it, and stays on that site.
        let found: Option<(String, Uuid)> = sqlx::query_as(AssertSqlSafe(tenant_scoped(
            "SELECT uri, tenant_id FROM file_managed WHERE id = $1 /*TENANT*/",
        )))
        .bind(file.id)
        .fetch_optional(&self.pool)
        .await
        .context("failed to look up file")?;
        let tenant = match &found {
            Some((_, tenant)) => *tenant,
            None => file
                .tenant_id
                .unwrap_or_else(crate::tenant_scope::write_tenant),
        };
        let existing = found.map(|(uri, _)| uri);

        let is_new = existing.is_none();
        // Set when the URI is the one the caller kept, not a fresh one.
        let mut kept_at = false;
        let (uri, bytes_changed) = match existing {
            Some(uri) => {
                let changed = match self.storage.read(&uri).await {
                    Ok(stored) => stored != file.data,
                    Err(_) => true,
                };
                (uri, changed)
            }
            None => match self.kept_uri(place.uri).await? {
                Some(kept) => {
                    kept_at = true;
                    (kept, true)
                }
                None => (self.new_storage_uri(file.filename, file.tenant_id)?, true),
            },
        };
        // The kept address, for a new file only, and only while no other file
        // of the site answers at it. The address of the storage key itself is
        // no public path.
        let own_address =
            crate::file::prefix::public_path_of(uri.strip_prefix("local://").unwrap_or(&uri));
        let public_path = match place.public_path {
            Some(address) if is_new && address != own_address => {
                self.free_address(tenant, file.id, address).await?
            }
            _ => None,
        };

        if bytes_changed {
            self.storage
                .write(&uri, file.data)
                .await
                .context("failed to write file to storage")?;
        }

        let now = chrono::Utc::now().timestamp();
        // An image's upright size, read from its header, for the `width` and
        // `height` its pictures are drawn with.
        let dimensions: Option<(i32, i32)> = file
            .mime_type
            .starts_with("image/")
            .then(|| crate::services::image_style::upright_dimensions(file.data))
            .flatten()
            .and_then(|(w, h)| Some((i32::try_from(w).ok()?, i32::try_from(h).ok()?)));
        // An id another site's file holds updates nothing (the tenant guard in
        // the upsert), which is a refusal, with the new bytes taken back out.
        let written = sqlx::query(
            r#"
            INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, created, changed, tenant_id, scan_verdict, scan_provider, width, height, public_path)
            VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8, $10, $11, $12, $13, $14, $15)
            ON CONFLICT (id) DO UPDATE SET
                filename = EXCLUDED.filename,
                width = EXCLUDED.width,
                height = EXCLUDED.height,
                filemime = EXCLUDED.filemime,
                filesize = EXCLUDED.filesize,
                status = EXCLUDED.status,
                scan_verdict = EXCLUDED.scan_verdict,
                scan_provider = EXCLUDED.scan_provider,
                changed = EXCLUDED.changed
            WHERE file_managed.tenant_id = EXCLUDED.tenant_id
              AND ($9
               OR file_managed.filename IS DISTINCT FROM EXCLUDED.filename
               OR file_managed.filemime IS DISTINCT FROM EXCLUDED.filemime
               OR file_managed.status IS DISTINCT FROM EXCLUDED.status)
            "#,
        )
        .bind(file.id)
        .bind(file.owner_id)
        .bind(file.filename)
        .bind(&uri)
        .bind(file.mime_type)
        .bind(file.data.len() as i64)
        .bind(file.status as i16)
        .bind(now)
        .bind(bytes_changed)
        .bind(tenant)
        .bind(scanned.verdict)
        .bind(&scanned.provider)
        .bind(dimensions.map(|(w, _)| w))
        .bind(dimensions.map(|(_, h)| h))
        .bind(public_path.as_deref())
        .execute(&self.pool)
        .await;
        let written = match written {
            Ok(done) if done.rows_affected() == 0 && is_new => {
                if let Err(cleanup) = self.storage.delete(&uri).await {
                    warn!(error = %format!("{cleanup:#}"), uri = %uri, "failed to remove the bytes of a refused file");
                }
                bail!("file id {} is already in use", file.id);
            }
            other => other,
        };
        if let Err(e) = written {
            // New bytes with no row would be served to anyone as an unmanaged
            // file: take them back out. (A failure here leaves an object under
            // an unguessable new name, and is logged.)
            if is_new && let Err(cleanup) = self.storage.delete(&uri).await {
                warn!(error = %format!("{cleanup:#}"), uri = %uri, "failed to remove the bytes of an upload whose record was not written");
            }
            return Err(anyhow::Error::new(e).context("failed to write file record"));
        }

        // New bytes at a URI that had others, or at a kept URI an earlier file
        // may have held: every derivative made of the old ones goes, so the
        // next request makes it again from these.
        if bytes_changed && (!is_new || kept_at) {
            self.remove_derivatives(&uri).await;
        }

        let url = self.storage.public_url(&uri);

        debug!(
            id = %file.id,
            filename = %file.filename,
            uri = %uri,
            size = file.data.len(),
            "file stored"
        );

        Ok(UploadResult {
            id: file.id,
            filename: file.filename.to_string(),
            uri,
            url,
            size: file.data.len() as i64,
            mime_type: file.mime_type.to_string(),
        })
    }

    /// `uri`, when a new file may be stored there (S16): no row of any site
    /// names it, no erasure is queued for it, and the store holds nothing
    /// there, so keeping a config export's URI never replaces, or on a
    /// failure removes, an object this import did not write. On a
    /// case-insensitive directory an object stored under another spelling is
    /// one the store holds. `None` for no URI, or one that is taken. The
    /// caller holds the URI's reservation ([`Self::store_checked`]).
    async fn kept_uri(&self, uri: Option<&str>) -> Result<Option<String>> {
        let Some(uri) = uri else {
            return Ok(None);
        };
        let taken: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM file_managed WHERE uri = $1) \
             OR EXISTS(SELECT 1 FROM pending_file_erasure WHERE lower(uri) = lower($1))",
        )
        .bind(uri)
        .fetch_one(&self.pool)
        .await
        .context("failed to look up a kept storage URI")?;
        if taken {
            return Ok(None);
        }
        Ok(match self.storage.exists(uri).await {
            Ok(false) => Some(uri.to_string()),
            Ok(true) | Err(_) => None,
        })
    }

    /// `address`, when no file of `tenant` but `id` answers at it, by public
    /// path or by a storage key (S16); `None` otherwise.
    async fn free_address(&self, tenant: Uuid, id: Uuid, address: &str) -> Result<Option<String>> {
        if !crate::file::prefix::is_public_path(address) {
            return Ok(None);
        }
        let key = address.strip_prefix("/files/").unwrap_or(address);
        let held: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM file_managed WHERE tenant_id = $1 AND id <> $2 \
             AND (public_path = $3 OR uri = $4))",
        )
        .bind(tenant)
        .bind(id)
        .bind(address)
        .bind(format!("local://{key}"))
        .fetch_one(&self.pool)
        .await
        .context("failed to look up a kept address")?;
        Ok((!held).then(|| address.to_string()))
    }

    /// A fresh storage URI for `filename`, under the tenant's prefix if it has
    /// one. The scheme is the storage's own.
    fn new_storage_uri(&self, filename: &str, tenant_id: Option<Uuid>) -> Result<String> {
        // Determine tenant prefix for URI. Default tenant uses no prefix
        // (backward compatible with existing files).
        let tenant_prefix = match tenant_id {
            // The site's id, not its name: no lookup per upload, and a site
            // named like a reserved route (`styles`) cannot capture the path.
            Some(t) if t != crate::models::tenant::DEFAULT_TENANT_ID => {
                format!("{}/", t.simple())
            }
            _ => String::new(),
        };

        let now = chrono::Utc::now();
        let unique_id = Uuid::now_v7().simple().to_string();
        let safe_name = sanitize_filename(filename);

        // Every backend keys files as `local://<key>` (`file/storage.rs`): the
        // scheme names the site's file store, not the medium, so a site that
        // moves from a directory to a bucket keeps every URI.
        match self.storage.scheme() {
            "local" | "s3" => Ok(build_storage_uri(
                "local",
                &tenant_prefix,
                now,
                &unique_id,
                &safe_name,
            )),
            scheme => bail!("unsupported storage scheme: {scheme}"),
        }
    }

    /// List all files.
    pub async fn list(&self) -> Result<Vec<FileInfo>> {
        let rows: Vec<FileRow> = sqlx::query_as(AssertSqlSafe(tenant_scoped(
            "SELECT id, owner_id, filename, uri, filemime, filesize, status, created, changed FROM file_managed WHERE true /*TENANT*/ ORDER BY created DESC"
        )))
        .fetch_all(&self.pool)
        .await
        .context("failed to list files")?;

        Ok(rows.into_iter().map(FileInfo::from).collect())
    }

    /// List files with pagination.
    pub async fn list_paginated(&self, limit: i64, offset: i64) -> Result<Vec<FileInfo>> {
        let rows: Vec<FileRow> = sqlx::query_as(AssertSqlSafe(tenant_scoped(
            "SELECT id, owner_id, filename, uri, filemime, filesize, status, created, changed FROM file_managed WHERE true /*TENANT*/ ORDER BY created DESC LIMIT $1 OFFSET $2"
        )))
        .bind(limit)
        .bind(offset)
        .fetch_all(&self.pool)
        .await
        .context("failed to list files")?;

        Ok(rows.into_iter().map(FileInfo::from).collect())
    }

    /// List files with optional status filter.
    pub async fn list_by_status(
        &self,
        status: Option<FileStatus>,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<FileInfo>> {
        let rows: Vec<FileRow> = match status {
            Some(s) => {
                sqlx::query_as(AssertSqlSafe(tenant_scoped(
                    "SELECT id, owner_id, filename, uri, filemime, filesize, status, created, changed FROM file_managed WHERE status = $1 /*TENANT*/ ORDER BY created DESC LIMIT $2 OFFSET $3"
                )))
                .bind(s as i16)
                .bind(limit)
                .bind(offset)
                .fetch_all(&self.pool)
                .await
                .context("failed to list files by status")?
            }
            None => {
                sqlx::query_as(AssertSqlSafe(tenant_scoped(
                    "SELECT id, owner_id, filename, uri, filemime, filesize, status, created, changed FROM file_managed WHERE true /*TENANT*/ ORDER BY created DESC LIMIT $1 OFFSET $2"
                )))
                .bind(limit)
                .bind(offset)
                .fetch_all(&self.pool)
                .await
                .context("failed to list files")?
            }
        };

        Ok(rows.into_iter().map(FileInfo::from).collect())
    }

    /// One page of the admin file listing, and how many files match.
    ///
    /// `like` is an `ILIKE` pattern matched against the file name, bound as a
    /// parameter like `status`. `order_by` must come from the listing's own
    /// list of sortable columns (see `routes::admin_list`), never from the
    /// request.
    pub async fn admin_page(
        &self,
        status: Option<FileStatus>,
        like: Option<&str>,
        order_by: &str,
        limit: i64,
        offset: i64,
    ) -> Result<(Vec<FileInfo>, i64)> {
        let mut conditions = crate::tenant_scope::sql_filter("tenant_id");
        let mut n = 0;
        if status.is_some() {
            n += 1;
            conditions.push_str(&format!(" AND status = ${n}"));
        }
        if like.is_some() {
            n += 1;
            conditions.push_str(&format!(" AND filename ILIKE ${n}"));
        }
        // Ties: newest first, then the id; a sort by `created` needs only
        // the id after it.
        let ties = if order_by.starts_with("created ") {
            "id DESC"
        } else {
            "created DESC, id DESC"
        };
        let list_sql = format!(
            "SELECT id, owner_id, filename, uri, filemime, filesize, status, created, changed \
             FROM file_managed WHERE 1=1{conditions} \
             ORDER BY {order_by}, {ties} LIMIT ${} OFFSET ${}",
            n + 1,
            n + 2
        );
        let count_sql = format!("SELECT COUNT(*) FROM file_managed WHERE 1=1{conditions}");

        let mut list = sqlx::query_as::<_, FileRow>(AssertSqlSafe(list_sql));
        let mut count = sqlx::query_scalar::<_, i64>(AssertSqlSafe(count_sql));
        if let Some(s) = status {
            list = list.bind(s as i16);
            count = count.bind(s as i16);
        }
        if let Some(l) = like {
            list = list.bind(l);
            count = count.bind(l);
        }
        let rows = list
            .bind(limit)
            .bind(offset)
            .fetch_all(&self.pool)
            .await
            .context("failed to list the admin file page")?;
        let total = count
            .fetch_one(&self.pool)
            .await
            .context("failed to count the admin file page")?;
        Ok((rows.into_iter().map(FileInfo::from).collect(), total))
    }

    /// Count all files.
    pub async fn count(&self) -> Result<i64> {
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(tenant_scoped(
            "SELECT COUNT(*) FROM file_managed WHERE true /*TENANT*/",
        )))
        .fetch_one(&self.pool)
        .await
        .context("failed to count files")?;

        Ok(count)
    }

    /// Count files by status.
    pub async fn count_by_status(&self, status: FileStatus) -> Result<i64> {
        let count: i64 = sqlx::query_scalar(AssertSqlSafe(tenant_scoped(
            "SELECT COUNT(*) FROM file_managed WHERE status = $1 /*TENANT*/",
        )))
        .bind(status as i16)
        .fetch_one(&self.pool)
        .await
        .context("failed to count files by status")?;

        Ok(count)
    }

    /// List files with optional MIME type prefix and filename search filters.
    ///
    /// `mime_prefix` filters to files whose MIME type starts with the given
    /// string (e.g. `"image/"` for all images). `search` does a
    /// case-insensitive filename LIKE match. `scope` limits the rows to what
    /// the viewer may see (see [`MediaScope`]). All filters are AND-combined
    /// with an optional status filter.
    pub async fn list_filtered_media(
        &self,
        status: Option<FileStatus>,
        mime_prefix: Option<&str>,
        search: Option<&str>,
        scope: &MediaScope,
        sort: &str,
        limit: i64,
        offset: i64,
    ) -> Result<Vec<FileInfo>> {
        // Build the query dynamically based on filters. All user-supplied
        // values are bound as parameters (never interpolated); the scope's
        // item rule is the query builder's escaped output.
        let mut sql = tenant_scoped(
            "SELECT id, owner_id, filename, uri, filemime, filesize, status, created, changed FROM file_managed WHERE 1=1/*TENANT*/",
        );
        let (filters, mut param_idx, binds) = media_filters(status, mime_prefix, search, scope);
        sql.push_str(&filters);

        let order = match sort {
            "oldest" => "ORDER BY created ASC",
            "name" => "ORDER BY filename ASC",
            "size" => "ORDER BY filesize DESC",
            _ => "ORDER BY created DESC", // "newest" (default)
        };
        sql.push_str(&format!(" {order} LIMIT ${param_idx}"));
        param_idx += 1;
        sql.push_str(&format!(" OFFSET ${param_idx}"));

        let query = bind_media!(sqlx::query_as::<_, FileRow>(AssertSqlSafe(sql)), binds)
            .bind(limit)
            .bind(offset);

        let rows = query
            .fetch_all(&self.pool)
            .await
            .context("failed to list filtered media")?;

        Ok(rows.into_iter().map(FileInfo::from).collect())
    }

    /// A page of the files the browse API lists (BG15 part 8): the filters
    /// and scope of [`Self::list_filtered_media`], read by cursor, never by
    /// offset, each with the media item that owns it. `after` is the place
    /// of the last file of the page before; `limit` the page's size. The
    /// files, and the place of the last when more follow.
    #[allow(clippy::too_many_arguments)] // The filters of `list_filtered_media`, and the page.
    pub async fn browse_media(
        &self,
        status: Option<FileStatus>,
        mime_prefix: Option<&str>,
        search: Option<&str>,
        scope: &MediaScope,
        sort: BrowseSort,
        after: Option<&BrowseCursor>,
        limit: i64,
    ) -> Result<(Vec<BrowsedFile>, Option<BrowseCursor>)> {
        let (filters, mut param_idx, binds) = media_filters(status, mime_prefix, search, scope);
        let key = sort.key();
        let direction = if sort.descending() { "DESC" } else { "ASC" };
        let mut past = String::new();
        if after.is_some() {
            past = format!(
                " AND ({key}, id) {} (${param_idx}, ${})",
                if sort.descending() { "<" } else { ">" },
                param_idx + 1
            );
            param_idx += 2;
        }
        // The page is chosen from `file_managed` alone; the media items of its
        // rows follow by primary key.
        let sql = tenant_scoped(&format!(
            "SELECT f.id, f.owner_id, f.filename, f.uri, f.filemime, f.filesize, f.status, \
             f.created, f.changed, f.media_id, m.type, {alt}, \
             COALESCE(m.fields ->> 'decorative' IN ('true', '1'), false) \
             FROM (SELECT id, owner_id, filename, uri, filemime, filesize, status, created, \
             changed, media_id, tenant_id FROM file_managed WHERE 1=1/*TENANT*/{filters}{past} \
             ORDER BY {key} {direction}, id {direction} LIMIT ${param_idx}) f \
             LEFT JOIN item m ON m.id = f.media_id AND m.tenant_id = f.tenant_id AND m.kind = 5 \
             ORDER BY f.{key} {direction}, f.id {direction}",
            alt = crate::content::media::alt_sql("m"),
        ));
        let mut query = bind_media!(sqlx::query(AssertSqlSafe(sql)), binds);
        if let Some(cursor) = after {
            query = match &cursor.key {
                BrowseKey::Number(n) => query.bind(*n),
                BrowseKey::Name(name) => query.bind(name.clone()),
            }
            .bind(cursor.id);
        }
        query = query.bind(limit + 1);
        let rows = query
            .fetch_all(&self.pool)
            .await
            .context("failed to browse media")?;
        let mut files = rows
            .into_iter()
            .map(|row| {
                use sqlx::Row;
                Ok(BrowsedFile {
                    file: FileInfo::from(FileRow {
                        id: row.try_get(0)?,
                        owner_id: row.try_get(1)?,
                        filename: row.try_get(2)?,
                        uri: row.try_get(3)?,
                        filemime: row.try_get(4)?,
                        filesize: row.try_get(5)?,
                        status: row.try_get(6)?,
                        created: row.try_get(7)?,
                        changed: row.try_get(8)?,
                    }),
                    media_id: row.try_get(9)?,
                    media_type: row.try_get(10)?,
                    alt: row.try_get(11)?,
                    decorative: row.try_get(12)?,
                })
            })
            .collect::<Result<Vec<_>, sqlx::Error>>()
            .context("failed to read a browsed file")?;
        let more = files.len() > usize::try_from(limit).unwrap_or(0);
        files.truncate(usize::try_from(limit).unwrap_or(0));
        let next = files
            .last()
            .filter(|_| more)
            .map(|last| BrowseCursor::of(sort, &last.file));
        Ok((files, next))
    }

    /// Count files matching optional MIME prefix, search, and status filters.
    ///
    /// Filter semantics match [`Self::list_filtered_media`].
    pub async fn count_filtered_media(
        &self,
        status: Option<FileStatus>,
        mime_prefix: Option<&str>,
        search: Option<&str>,
        scope: &MediaScope,
    ) -> Result<i64> {
        let mut sql = tenant_scoped("SELECT COUNT(*) FROM file_managed WHERE 1=1/*TENANT*/");
        let (filters, _, binds) = media_filters(status, mime_prefix, search, scope);
        sql.push_str(&filters);

        let query = bind_media!(sqlx::query_scalar::<_, i64>(AssertSqlSafe(sql)), binds);

        let count = query
            .fetch_one(&self.pool)
            .await
            .context("failed to count filtered media")?;

        Ok(count)
    }

    /// The files `ids` of the current site, in no order; one it does not hold
    /// is left out.
    pub async fn find_many(&self, ids: &[Uuid]) -> Result<Vec<FileInfo>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let rows = sqlx::query_as::<_, FileRow>(AssertSqlSafe(tenant_scoped(
            "SELECT id, owner_id, filename, uri, filemime, filesize, status, created, changed FROM file_managed WHERE id = ANY($1) /*TENANT*/"
        )))
        .bind(ids)
        .fetch_all(&self.pool)
        .await
        .context("failed to fetch files")?;

        Ok(rows.into_iter().map(FileInfo::from).collect())
    }

    /// Get file info by ID.
    pub async fn get(&self, id: Uuid) -> Result<Option<FileInfo>> {
        let row = sqlx::query_as::<_, FileRow>(AssertSqlSafe(tenant_scoped(
            "SELECT id, owner_id, filename, uri, filemime, filesize, status, created, changed FROM file_managed WHERE id = $1 /*TENANT*/"
        )))
        .bind(id)
        .fetch_optional(&self.pool)
        .await
        .context("failed to fetch file")?;

        Ok(row.map(FileInfo::from))
    }

    /// Mark a file as permanent (attached to content).
    pub async fn mark_permanent(&self, id: Uuid) -> Result<bool> {
        let result = sqlx::query(AssertSqlSafe(tenant_scoped(
            "UPDATE file_managed SET status = $1, changed = $2 WHERE id = $3 /*TENANT*/",
        )))
        .bind(FileStatus::Permanent as i16)
        .bind(chrono::Utc::now().timestamp())
        .bind(id)
        .execute(&self.pool)
        .await
        .context("failed to update file status")?;

        Ok(result.rows_affected() > 0)
    }

    /// Mark multiple files as permanent.
    pub async fn mark_permanent_batch(&self, ids: &[Uuid]) -> Result<u64> {
        if ids.is_empty() {
            return Ok(0);
        }

        let result = sqlx::query(AssertSqlSafe(tenant_scoped(
            r#"
            UPDATE file_managed
            SET status = $1, changed = $2
            WHERE id = ANY($3) /*TENANT*/
            "#,
        )))
        .bind(FileStatus::Permanent as i16)
        .bind(chrono::Utc::now().timestamp())
        .bind(ids)
        .execute(&self.pool)
        .await
        .context("failed to update file statuses")?;

        Ok(result.rows_affected())
    }

    /// Delete a file (both storage and database record), and purge its
    /// addresses at the edge. With its row goes a media item made for it that
    /// nothing else keeps (the `file_managed_delete_media` trigger).
    pub async fn delete(&self, id: Uuid) -> Result<bool> {
        // Get file info first
        let Some(file) = self.get(id).await? else {
            return Ok(false);
        };

        // Storage first, and the row only once the bytes are gone: a row kept
        // keeps the access check, where an object left with no row would be
        // served to anyone as an unmanaged file. A file already missing from
        // the store deletes cleanly (both backends treat that as success).
        // Its derivatives go first, so a file stored at the same key later
        // is never served one made of these bytes.
        self.remove_derivatives(&file.uri).await;
        self.storage
            .delete(&file.uri)
            .await
            .with_context(|| format!("failed to delete {} from storage", file.uri))?;

        // Delete database record
        let result = sqlx::query(AssertSqlSafe(tenant_scoped(
            "DELETE FROM file_managed WHERE id = $1 /*TENANT*/",
        )))
        .bind(id)
        .execute(&self.pool)
        .await
        .context("failed to delete file record")?;

        if result.rows_affected() > 0 {
            crate::edge_cache::purge([crate::edge_cache::tags::file_tag(&file.uri)]);
        }
        debug!(id = %id, "file deleted");
        Ok(result.rows_affected() > 0)
    }

    /// Unregister a `file_managed` row inside the caller's transaction,
    /// without touching storage.
    ///
    /// `trovato import`'s `delete` record uses this, not [`Self::delete`]:
    /// storage deletion is not transactional (there is no rolling it back),
    /// so running it inside the import's transaction could remove bytes a
    /// later line's failure then has no way to put back. The caller queues
    /// the bytes for removal once the whole import's transaction has
    /// committed instead (`import::Run::file_bytes_to_remove`), so a rolled
    /// back import never removes a byte, and a committed one still ends up
    /// with no bytes kept behind a row that no longer exists to gate access
    /// to them. An item that names it keeps its
    /// value, as after [`Self::delete`].
    pub async fn delete_row_in(
        tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
        id: Uuid,
    ) -> Result<bool> {
        let result = sqlx::query(AssertSqlSafe(tenant_scoped(
            "DELETE FROM file_managed WHERE id = $1 /*TENANT*/",
        )))
        .bind(id)
        .execute(&mut **tx)
        .await
        .context("failed to delete file record")?;
        Ok(result.rows_affected() > 0)
    }

    /// Serialize a new cached image with erasure of its managed original.
    pub(crate) async fn store_managed_derivative(
        &self,
        original: &str,
        copy: &str,
        data: &[u8],
    ) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let source: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM file_managed WHERE uri=$1 FOR KEY SHARE")
                .bind(original)
                .fetch_optional(&mut *tx)
                .await?;
        if source.is_some() {
            self.storage.write(copy, data).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Remove the derivatives of every style version no longer current: each
    /// `styles/<style>.<version>/` directory whose style now has another
    /// version, or no longer resolves at all (a deleted style, a width its
    /// set no longer lists). Unversioned directories, which the previous
    /// release reads and writes, are left for a later release to remove.
    /// The number of directories removed.
    ///
    /// On a `host` mode install each site has a tree of its own
    /// (`{site}/styles/`, S16), and a call sweeps one tree, the next in turn:
    /// each tree is a request to the file store, so a cron run that listed
    /// them all took longer with every site, every minute, to find what only
    /// the edit of a style leaves behind (BG178). An old directory waits as
    /// many runs as there are trees. It costs its bytes and nothing else: no
    /// address is served from it.
    ///
    /// # Errors
    ///
    /// When the store cannot list its style directories; a directory that
    /// fails to delete is logged and tried again when its tree is swept next:
    /// on the next run, or on a `host` mode install at its site's next turn.
    pub async fn sweep_stale_derivatives(&self) -> Result<u64> {
        use crate::models::tenant::DEFAULT_TENANT_ID;
        crate::services::image_style::reload(&self.pool).await?;
        if !self.hosted {
            return self.sweep_tree(None).await;
        }
        let next: Uuid = sqlx::query_scalar(NEXT_SWEEP_SQL)
            .bind(DEFAULT_TENANT_ID)
            .fetch_one(&self.pool)
            .await
            .context("failed to take the next site's turn")?;
        self.sweep_tree(Some(next).filter(|site| *site != DEFAULT_TENANT_ID))
            .await
    }

    /// [`Self::sweep_stale_derivatives`] for one tree: the network's
    /// (`None`) or `site`'s own. The directories first, then the styles read
    /// fresh: a directory is made only after its version was saved, so every
    /// directory listed here has its version in what is read next, even one
    /// another server saved a moment ago and this one has not reloaded yet.
    /// The styles are read only for a tree that has a directory not of a
    /// current version.
    async fn sweep_tree(&self, site: Option<Uuid>) -> Result<u64> {
        let site = site.map(|s| s.simple().to_string());
        let dirs = match &site {
            None => self.storage.stored_styles().await?,
            Some(site) => self.storage.stored_site_styles(site).await?,
        };
        let stale = |dirs: &[String]| -> Vec<String> {
            dirs.iter()
                .filter(|dir| {
                    let Some((style, Some(version))) =
                        crate::services::image_style::split_segment(dir)
                    else {
                        return false;
                    };
                    !crate::services::image_style::resolve(style)
                        .is_some_and(|c| c.version == version)
                })
                .cloned()
                .collect()
        };
        let candidates = stale(&dirs);
        if candidates.is_empty() {
            return Ok(0);
        }
        crate::services::image_style::reload(&self.pool).await?;
        let mut removed = 0;
        for dir in stale(&candidates) {
            let deleted = match &site {
                None => self.storage.delete_style(&dir).await,
                Some(site) => self.storage.delete_site_style(site, &dir).await,
            };
            match deleted {
                Ok(()) => removed += 1,
                Err(e) => {
                    warn!(error = %format!("{e:#}"), style = %dir, site = ?site, "failed to remove old derivatives");
                }
            }
        }
        Ok(removed)
    }

    /// Every key a derivative of the original at `uri` may be stored at: under
    /// each style directory of the network's tree, and, for an original under
    /// a site's prefix, of the site's own tree (S16). `styles` caches the
    /// listings, by site prefix (`""` for the network's), for a caller that
    /// asks for many originals.
    async fn derivative_copies(
        &self,
        uri: &str,
        styles: &mut HashMap<String, Vec<String>>,
    ) -> Result<Vec<String>> {
        let path = uri.strip_prefix("local://").unwrap_or(uri);
        if !styles.contains_key("") {
            styles.insert(String::new(), self.storage.stored_styles().await?);
        }
        let mut copies: Vec<String> = styles[""]
            .iter()
            .map(|name| crate::services::image_style::derivative_uri(name, path))
            .collect();
        if let Some(site) = crate::file::prefix::prefix_of(path).filter(|_| self.hosted) {
            if !styles.contains_key(site) {
                let listed = self.storage.stored_site_styles(site).await?;
                styles.insert(site.to_string(), listed);
            }
            copies.extend(
                styles[site].iter().map(|name| {
                    crate::services::image_style::placed_derivative_uri(name, path, true)
                }),
            );
        }
        Ok(copies)
    }

    /// Remove every stored derivative of the original at `uri`, in every
    /// style directory, versioned or not: its bytes changed, or it is gone, so
    /// none of them shows it any more, and a file stored at that key later is
    /// never served one made of these bytes. A failure is logged; the
    /// derivative it leaves is served until the style's next version.
    pub async fn remove_derivatives(&self, uri: &str) {
        let copies = match self.derivative_copies(uri, &mut HashMap::new()).await {
            Ok(copies) => copies,
            Err(e) => {
                warn!(error = %format!("{e:#}"), uri = %uri, "failed to list derivatives to remove");
                return;
            }
        };
        for copy in copies {
            if let Err(e) = self.storage.delete(&copy).await {
                warn!(error = %format!("{e:#}"), uri = %copy, "failed to remove an old derivative");
            }
        }
    }

    /// Record the upright size of the managed image at `uri` from its bytes
    /// `data`, when its row has none yet (a file stored before sizes were
    /// recorded). Its `changed` time is left alone: nothing a person edited
    /// changed. A failure is logged and the image is drawn without a size,
    /// as before.
    pub async fn record_missing_dimensions(&self, uri: &str, data: &[u8]) {
        let Some((w, h)) = crate::services::image_style::upright_dimensions(data)
            .and_then(|(w, h)| Some((i32::try_from(w).ok()?, i32::try_from(h).ok()?)))
        else {
            return;
        };
        let done = sqlx::query(AssertSqlSafe(tenant_scoped(
            "UPDATE file_managed SET width = $1, height = $2 \
             WHERE uri = $3 AND (width IS NULL OR height IS NULL) /*TENANT*/",
        )))
        .bind(w)
        .bind(h)
        .bind(uri)
        .execute(&self.pool)
        .await;
        if let Err(e) = done {
            warn!(error = %e, uri = %uri, "failed to record an image's size");
        }
    }

    /// Delete the object at `uri`, and say whether this store held it.
    ///
    /// `false` is not proof that the object is gone: a server or a command
    /// whose storage settings differ from the uploader's finds nothing where
    /// the other store still has the file.
    async fn delete_held(&self, uri: &str) -> Result<bool> {
        let held = self.storage.exists(uri).await?;
        // Asked either way: a store that refuses to delete says so here.
        self.storage.delete(uri).await?;
        Ok(held)
    }

    /// This service's store as [`FILE_STORE_KEY`] names it: the bucket and
    /// prefix, or `local` for any directory, since one shared directory may be
    /// mounted at another path on each server.
    fn store_name(&self) -> String {
        match self.storage.scheme() {
            "local" => "local".to_owned(),
            _ => self.storage.describe(),
        }
    }

    /// Record this service's store as the one the site keeps its files in. A
    /// server does this as it starts; the last one started decides.
    ///
    /// # Errors
    ///
    /// When the database cannot be read or written.
    pub async fn record_site_store(&self) -> Result<()> {
        use crate::models::SiteConfig;
        let store = serde_json::Value::from(self.store_name());
        if SiteConfig::get(&self.pool, FILE_STORE_KEY).await?.as_ref() != Some(&store) {
            SiteConfig::set(&self.pool, FILE_STORE_KEY, store).await?;
        }
        Ok(())
    }

    /// Whether this service's store is the one the site's servers use, or none
    /// has said yet. Copying the files to a bucket leaves the directory as it
    /// was, so a process still set to the old store can hold a file, delete it
    /// there, and leave the copy the site serves.
    async fn has_the_site_store(&self) -> Result<bool> {
        let recorded = crate::models::SiteConfig::get(&self.pool, FILE_STORE_KEY).await?;
        let Some(site) = recorded.as_ref().and_then(serde_json::Value::as_str) else {
            return Ok(true);
        };
        let own = self.store_name();
        if site == own {
            return Ok(true);
        }
        warn!(
            store = %own,
            site_store = %site,
            "this process is not set to the file store the site's servers use; \
             it removes no files, and leaves them to the servers"
        );
        Ok(false)
    }

    /// The queued objects this process need not look for yet.
    fn not_held_lately(&self) -> Vec<String> {
        let mut not_held = self
            .not_held
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        not_held.retain(|_, looked| looked.elapsed() < LOOK_AGAIN_AFTER);
        not_held.keys().cloned().collect()
    }

    /// Remove the queued objects: the files of deleted accounts and other
    /// objects whose rows are gone. Returns how many. Workers claim disjoint
    /// rows, and a process set to another store than the site's claims none.
    ///
    /// A row goes only once this store held its object and deleted it. A
    /// failed deletion is tried again in five minutes. An object this store
    /// does not hold stays due, for the process whose store has it; this one
    /// looks again in a day. Until then the row keeps the path from being
    /// served. The original goes after its derivatives, so a retry still finds
    /// it.
    pub async fn erase_pending_files(&self) -> Result<u64> {
        self.erase_pending(None).await
    }

    /// [`Self::erase_pending_files`] for the queued objects `uris` alone, such
    /// as the files a media item's delete just queued: how many it removed.
    /// One it fails stays queued for the next run of the cleanup.
    ///
    /// # Errors
    ///
    /// A statement's failure.
    pub async fn erase_pending_uris(&self, uris: &[String]) -> Result<usize> {
        if uris.is_empty() {
            return Ok(0);
        }
        let removed = self.erase_pending(Some(uris)).await?;
        Ok(usize::try_from(removed).unwrap_or(usize::MAX))
    }

    /// The loop of [`Self::erase_pending_files`], over every queued object or
    /// over `only`.
    async fn erase_pending(&self, only: Option<&[String]>) -> Result<u64> {
        if !self.has_the_site_store().await? {
            return Ok(0);
        }
        let mut removed = 0;
        loop {
            let skipped = self.not_held_lately();
            let mut tx = self.pool.begin().await?;
            let uris: Vec<String> = sqlx::query_scalar(
                "SELECT uri FROM pending_file_erasure WHERE next_attempt <= now()
                 AND uri <> ALL($1)
                 AND ($2::text[] IS NULL OR uri = ANY($2))
                 ORDER BY next_attempt, uri LIMIT 64 FOR UPDATE SKIP LOCKED",
            )
            .bind(&skipped)
            .bind(only)
            .fetch_all(&mut *tx)
            .await?;
            if uris.is_empty() {
                tx.commit().await?;
                return Ok(removed);
            }
            let mut styles = HashMap::new();
            let mut done = Vec::new();
            let mut missing = Vec::new();
            for uri in &uris {
                let remove = async {
                    for copy in self.derivative_copies(uri, &mut styles).await? {
                        self.storage.delete(&copy).await?;
                    }
                    self.delete_held(uri).await
                };
                match remove.await {
                    Ok(true) => done.push(uri.clone()),
                    Ok(false) => missing.push(uri.clone()),
                    Err(error) => warn!(%uri, %error, "account file deletion deferred"),
                }
            }
            sqlx::query("DELETE FROM pending_file_erasure WHERE uri = ANY($1)")
                .bind(&done)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "UPDATE pending_file_erasure SET next_attempt = now() + interval '5 minutes' \
                 WHERE uri = ANY($1) AND uri <> ALL($2)",
            )
            .bind(&uris)
            .bind(&missing)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            if let Some(first) = missing.first() {
                warn!(
                    count = missing.len(),
                    %first,
                    store = %self.storage.describe(),
                    "files to erase are not in this store; they stay queued, for a server \
                     or command whose storage settings name the store that has them"
                );
                self.not_held
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .extend(
                        missing
                            .into_iter()
                            .map(|uri| (uri, std::time::Instant::now())),
                    );
            }
            removed += done.len() as u64;
        }
    }

    /// Cleanup temporary files older than the given age.
    ///
    /// Returns the number of files deleted.
    pub async fn cleanup_temp_files(&self, max_age_secs: i64) -> Result<u64> {
        if !self.has_the_site_store().await? {
            return Ok(0);
        }
        let cutoff = chrono::Utc::now().timestamp() - max_age_secs;

        // Get files to delete
        let files: Vec<FileRow> = sqlx::query_as(
            r#"
            SELECT id, owner_id, filename, uri, filemime, filesize, status, created, changed
            FROM file_managed
            WHERE status = $1 AND created < $2
            "#,
        )
        .bind(FileStatus::Temporary as i16)
        .bind(cutoff)
        .fetch_all(&self.pool)
        .await
        .context("failed to fetch temp files")?;

        let mut count = 0u64;

        for file in files {
            // Keep the row (and the access check) when the bytes could not be
            // deleted; the next run tries again.
            let held = match self.delete_held(&file.uri).await {
                Ok(held) => held,
                Err(e) => {
                    warn!(error = %format!("{e:#}"), uri = %file.uri, "failed to delete temp file from storage");
                    continue;
                }
            };

            // Delete the record. Bytes this store does not hold may be in
            // another process's, so their path stays queued for that one.
            let deleted = if held {
                "DELETE FROM file_managed WHERE id = $1"
            } else {
                "WITH gone AS (DELETE FROM file_managed WHERE id = $1 RETURNING uri) \
                 INSERT INTO pending_file_erasure (uri) SELECT uri FROM gone \
                 ON CONFLICT DO NOTHING"
            };
            if let Err(e) = sqlx::query(deleted).bind(file.id).execute(&self.pool).await {
                warn!(error = %e, id = %file.id, "failed to delete temp file record");
            } else {
                count += 1;
            }
        }

        if count > 0 {
            info!(count = count, "cleaned up temporary files");
        }

        Ok(count)
    }

    /// Get the storage backend.
    pub fn storage(&self) -> &Arc<dyn FileStorage> {
        &self.storage
    }

    /// Load file data by path (convenience for image processing, etc.).
    pub async fn load_file_data(&self, path: &str) -> Result<Option<Vec<u8>>> {
        match self.storage.read(path).await {
            Ok(data) => Ok(Some(data)),
            Err(e) if super::storage::is_not_found(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }
}

/// Validate that file content matches the declared MIME type using magic bytes.
///
/// For file types with well-known magic byte signatures (images, PDF, ZIP, GZIP),
/// this verifies the actual content matches. For document types without reliable
/// magic bytes (CSV, plain text, Office XML), validation is skipped since these
/// are inherently safe (non-executable).
fn validate_magic_bytes(data: &[u8], declared_mime: &str) -> Result<()> {
    // Types that require magic byte validation
    let expected_mimes: &[&str] = match declared_mime {
        "image/jpeg" => &["image/jpeg"],
        "image/png" => &["image/png"],
        "image/gif" => &["image/gif"],
        "image/webp" => &["image/webp"],
        "application/pdf" => &["application/pdf"],
        "application/zip" => &["application/zip"],
        "application/gzip" => &["application/gzip"],
        // Office formats (docx/xlsx) are ZIP archives internally. The sniffer
        // names a document that has the Office parts by its own type, which is
        // as good a match as the plain ZIP it names one that has not (B297c: a
        // DOCX with `word/document.xml` was refused as a mismatch of itself).
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => &[
            "application/zip",
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ],
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => &[
            "application/zip",
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        ],
        // An ODT is a ZIP with a stored `mimetype` entry first: checked by hand.
        ODT_MIME => return validate_odt(data),
        // Legacy Office formats have OLE magic bytes detected as application/x-ole-storage
        "application/msword" | "application/vnd.ms-excel" => return Ok(()),
        // Text-based formats have no reliable magic bytes
        "text/plain" | "text/csv" => return Ok(()),
        _ => return Ok(()),
    };

    let detected = infer::get(data);
    match detected {
        Some(kind) => {
            if expected_mimes.contains(&kind.mime_type()) {
                Ok(())
            } else {
                bail!(
                    "file content does not match declared type: declared {declared_mime}, detected {}",
                    kind.mime_type()
                );
            }
        }
        None => {
            // infer couldn't detect the type. For types that should have detectable magic
            // bytes (images, PDF, archives), this is suspicious.
            match declared_mime {
                "text/plain" | "text/csv" => Ok(()),
                _ => bail!("could not verify file content for declared type {declared_mime}"),
            }
        }
    }
}

/// An ODT is a ZIP whose first entry is `mimetype`, stored uncompressed, holding
/// exactly the ODT MIME type. A renamed ZIP of anything else fails.
fn validate_odt(data: &[u8]) -> Result<()> {
    const NAME: &[u8] = b"mimetype";
    let ok = data.len() >= 30
        && data.starts_with(b"PK\x03\x04")
        && u16::from_le_bytes([data[8], data[9]]) == 0
        && u16::from_le_bytes([data[26], data[27]]) as usize == NAME.len()
        && data.get(30..30 + NAME.len()) == Some(NAME)
        && {
            let extra = u16::from_le_bytes([data[28], data[29]]) as usize;
            let start = 30 + NAME.len() + extra;
            u32::from_le_bytes([data[22], data[23], data[24], data[25]]) as usize == ODT_MIME.len()
                && data.get(start..start + ODT_MIME.len()) == Some(ODT_MIME.as_bytes())
        };
    if ok {
        Ok(())
    } else {
        bail!("file content is not an OpenDocument text document")
    }
}

/// Build the storage URI for an uploaded file.
///
/// Layout: `{scheme}://{tenant_prefix}{YYYY}/{MM}/{unique_id}_{safe_name}`.
///
/// `unique_id` is the full 32-hex-character [`Uuid::now_v7`] (via `.simple()`)
/// and is embedded verbatim. It must NOT be truncated: the first 16 hex chars
/// of a UUIDv7 are the 48-bit millisecond timestamp, its version nibble, and
/// only the 12-bit `rand_a` field, so two same-named uploads in the same
/// millisecond could produce identical URIs and collide on the
/// `file_managed_uri_key` unique constraint. The full UUID carries the 62-bit
/// `rand_b` field as well, making collisions negligible.
fn build_storage_uri(
    scheme: &str,
    tenant_prefix: &str,
    now: chrono::DateTime<chrono::Utc>,
    unique_id: &str,
    safe_name: &str,
) -> String {
    format!(
        "{scheme}://{tenant_prefix}{}/{}/{unique_id}_{safe_name}",
        now.format("%Y"),
        now.format("%m"),
    )
}

/// Sanitize a filename for safe storage.
pub(crate) fn sanitize_filename(filename: &str) -> String {
    use std::path::Path;

    // Get just the filename part (no path)
    let name = Path::new(filename)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or(filename);

    // Replace unsafe characters
    name.chars()
        .map(|c| match c {
            'a'..='z' | 'A'..='Z' | '0'..='9' | '.' | '-' | '_' => c,
            ' ' => '_',
            _ => '_',
        })
        .collect::<String>()
        .chars()
        .take(200)
        .collect()
}

impl std::fmt::Debug for FileService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FileService").finish()
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    //! Tests marked `SECURITY REGRESSION TEST` verify fixes for specific security
    //! findings from Epic 27. Do not remove without security review.

    use super::*;

    /// Every allowed MIME type has a file type group, or its group limit would
    /// silently not apply.
    #[test]
    fn every_allowed_mime_type_has_a_group() {
        for mime in ALLOWED_MIME_TYPES {
            assert!(
                mime_type_group(mime).is_some(),
                "{mime} is allowed but belongs to no type group"
            );
        }
        for (mime, group) in MIME_TYPE_GROUPS {
            assert!(
                ALLOWED_MIME_TYPES.contains(mime),
                "{mime} is grouped but not allowed"
            );
            assert!(
                crate::file::TYPE_GROUPS.iter().any(|(g, _)| g == group),
                "{mime} is in an unknown group {group}"
            );
        }
    }

    /// Baseline regression (P06): the storage URI must embed the FULL UUIDv7, so
    /// two same-named uploads within the same millisecond cannot collide on
    /// `file_managed_uri_key`.
    ///
    /// The two UUIDs below deliberately share their first 16 hex characters (the
    /// 48-bit ms timestamp + version + the 12-bit `rand_a`) — the worst case for
    /// same-millisecond uploads. The old code embedded only `&unique_id[..16]`,
    /// which is exactly that shared prefix, so both uploads produced identical
    /// URIs. Embedding the full 32-hex UUID keeps them distinct via `rand_b`.
    #[test]
    fn build_storage_uri_embeds_full_uuid_no_same_millisecond_collision() {
        use chrono::TimeZone;

        let a = Uuid::parse_str("01970000-0000-7000-8000-000000000001")
            .unwrap()
            .simple()
            .to_string();
        let b = Uuid::parse_str("01970000-0000-7000-8000-000000000002")
            .unwrap()
            .simple()
            .to_string();
        // Precondition: the old 16-char truncation would have collided.
        assert_eq!(
            &a[..16],
            &b[..16],
            "test setup: the truncated prefixes must be equal"
        );
        assert_ne!(a, b, "test setup: the full UUIDs must differ");

        let now = chrono::Utc.with_ymd_and_hms(2026, 7, 14, 0, 0, 0).unwrap();
        let uri_a = build_storage_uri("local", "", now, &a, "note.txt");
        let uri_b = build_storage_uri("local", "", now, &b, "note.txt");

        assert_ne!(
            uri_a, uri_b,
            "same-millisecond same-name uploads must yield distinct URIs"
        );
        assert!(
            uri_a.contains(&a),
            "URI must embed the full UUID, not a 16-char prefix: {uri_a}"
        );
        assert_eq!(
            uri_a,
            "local://2026/07/01970000000070008000000000000001_note.txt"
        );
        // A tenant prefix uses the same builder and full UUID.
        assert_eq!(
            build_storage_uri("local", "acme/", now, &a, "note.txt"),
            "local://acme/2026/07/01970000000070008000000000000001_note.txt"
        );
    }

    #[test]
    fn extension_table_agrees_with_the_allowlist_and_has_no_svg() {
        for (ext, mime) in EXTENSION_MIME_TYPES {
            assert!(
                ALLOWED_MIME_TYPES.contains(mime),
                "{ext} maps outside the allowlist"
            );
        }
        assert_eq!(mime_for_filename("x.svg"), None);
        assert_eq!(mime_for_filename("Photo.PNG"), Some("image/png"));
        assert_eq!(
            mime_for_filename("archive.tar.gz"),
            Some("application/gzip")
        );
        assert_eq!(mime_for_filename("README"), None);
    }

    #[test]
    fn test_file_status_conversion() {
        assert_eq!(FileStatus::from(0), FileStatus::Temporary);
        assert_eq!(FileStatus::from(1), FileStatus::Permanent);
        assert_eq!(FileStatus::from(99), FileStatus::Temporary);
    }

    // SECURITY REGRESSION TEST — Story 27.6 Finding #1: MIME allowlist blocks executables and SVG
    #[test]
    fn test_allowed_mime_types() {
        assert!(ALLOWED_MIME_TYPES.contains(&"image/jpeg"));
        assert!(ALLOWED_MIME_TYPES.contains(&"application/pdf"));
        assert!(!ALLOWED_MIME_TYPES.contains(&"application/x-executable"));
        assert!(!ALLOWED_MIME_TYPES.contains(&"application/x-sharedlib"));
        assert!(!ALLOWED_MIME_TYPES.contains(&"application/x-mach-binary"));
        // SVG excluded to prevent stored XSS
        assert!(!ALLOWED_MIME_TYPES.contains(&"image/svg+xml"));
    }

    // SECURITY REGRESSION TEST — Story 27.6 Finding #1: valid PNG passes magic byte check
    #[test]
    fn magic_bytes_valid_png() {
        // PNG magic bytes: 89 50 4E 47 0D 0A 1A 0A
        let png_data = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00];
        assert!(validate_magic_bytes(&png_data, "image/png").is_ok());
    }

    // SECURITY REGRESSION TEST — Story 27.6 Finding #1: PNG content declared as JPEG rejected
    #[test]
    fn magic_bytes_mismatch_rejects() {
        // PNG magic bytes declared as JPEG should fail
        let png_data = [0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00];
        assert!(validate_magic_bytes(&png_data, "image/jpeg").is_err());
    }

    // SECURITY REGRESSION TEST — Story 27.6 Finding #1: text formats skip validation
    #[test]
    fn magic_bytes_text_skips_validation() {
        // Plain text has no magic bytes, should pass
        assert!(validate_magic_bytes(b"Hello, world!", "text/plain").is_ok());
        assert!(validate_magic_bytes(b"col1,col2\nval1,val2", "text/csv").is_ok());
    }

    // SECURITY REGRESSION TEST — Story 27.6 Finding #1: empty data rejected for binary types
    #[test]
    fn magic_bytes_empty_rejects_binary_types() {
        // Empty data declared as image should fail
        assert!(validate_magic_bytes(&[], "image/jpeg").is_err());
    }

    // SECURITY REGRESSION TEST — Story 27.6 Finding #1: ELF binary disguised as JPEG rejected
    #[test]
    fn magic_bytes_elf_disguised_as_image() {
        // ELF magic bytes (Linux executable): 7F 45 4C 46
        let elf_data = [0x7F, 0x45, 0x4C, 0x46, 0x02, 0x01, 0x01, 0x00, 0x00, 0x00];
        assert!(
            validate_magic_bytes(&elf_data, "image/jpeg").is_err(),
            "ELF binary declared as image/jpeg should be rejected"
        );
        assert!(
            validate_magic_bytes(&elf_data, "image/png").is_err(),
            "ELF binary declared as image/png should be rejected"
        );
    }

    // SECURITY REGRESSION TEST — Story 27.6 Finding #1: PE executable disguised as image rejected
    #[test]
    fn magic_bytes_pe_disguised_as_image() {
        // PE/MZ magic bytes (Windows executable): 4D 5A
        let pe_data = [0x4D, 0x5A, 0x90, 0x00, 0x03, 0x00, 0x00, 0x00, 0x04, 0x00];
        assert!(
            validate_magic_bytes(&pe_data, "image/jpeg").is_err(),
            "PE executable declared as image/jpeg should be rejected"
        );
    }

    // SECURITY REGRESSION TEST — Story 27.6 Finding #1: valid JPEG passes magic byte check
    #[test]
    fn magic_bytes_valid_jpeg() {
        // JPEG magic bytes: FF D8 FF
        let jpeg_data = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, 0x4A, 0x46, 0x49, 0x46];
        assert!(validate_magic_bytes(&jpeg_data, "image/jpeg").is_ok());
    }

    /// A process that loads no plugins (the config CLI) must not record a file
    /// as scanned when the operator chose a plugin scanner.
    #[tokio::test]
    async fn a_process_without_plugins_refuses_when_a_plugin_scanner_is_chosen() {
        let pool = sqlx::postgres::PgPoolOptions::new()
            .connect_lazy("postgres://nobody:nothing@127.0.0.1:1/none")
            .expect("a lazy pool does not connect");
        let dir = tempfile::tempdir().expect("a temporary directory");
        let storage = Arc::new(crate::file::LocalFileStorage::new(
            dir.path().to_path_buf(),
            "http://localhost/files",
        ));
        let service = FileService::new(pool, storage).with_scan_unavailable(true);
        let refused = service
            .scan(Uuid::nil(), "a.txt", "text/plain", b"hello")
            .await
            .expect_err("no scanner can run here");
        assert!(refused.downcast_ref::<UploadRejected>().is_some());
    }
}
