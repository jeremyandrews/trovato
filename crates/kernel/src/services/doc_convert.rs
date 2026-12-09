//! Document conversion service (B297c).
//!
//! Converts a stored file (DOCX, ODT, PDF or plain text) to Markdown with
//! `trovato-doc-convert`, safely: the conversion runs on a blocking thread
//! under a time limit, so a panic in a parser becomes an error and a parser
//! that never returns is abandoned and reported; the images the document
//! carries are saved as permanent files owned by the source file's owner and
//! the Markdown is rewritten to point at their public URLs. The source file is
//! only read, never changed.
//!
//! The service decides nothing about who may convert: the caller (a route, or
//! the `doc-convert` host interface) has checked access to the file.
//!
//! Settings are the site config key `doc_convert`, a JSON object with
//! `max_input_bytes`, `max_pages` and `time_limit_secs`; a missing key takes
//! the converter crate's default, and the time limit defaults to 60 seconds.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sqlx::PgPool;
use uuid::Uuid;

use crate::file::{FileInfo, FileService, FileStatus};
use trovato_doc_convert::{ConvertError, DocKind, Limits, Report};

/// The site config key holding [`DocConvertSettings`].
pub const SETTINGS_KEY: &str = "doc_convert";

/// The default time limit of one conversion.
pub const DEFAULT_TIME_LIMIT_SECS: u64 = 60;

/// The settings of the conversion service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DocConvertSettings {
    /// Largest input, in bytes.
    pub max_input_bytes: u64,
    /// Most pages of a paginated document.
    pub max_pages: u32,
    /// Seconds one conversion may run before it is abandoned.
    pub time_limit_secs: u64,
}

impl Default for DocConvertSettings {
    fn default() -> Self {
        let limits = Limits::default();
        Self {
            max_input_bytes: limits.max_input_bytes,
            max_pages: limits.max_pages,
            time_limit_secs: DEFAULT_TIME_LIMIT_SECS,
        }
    }
}

/// What a caller may ask for. Every key is optional, and a limit can only be
/// made tighter than the site's setting, never looser.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConvertOptions {
    /// A lower page limit.
    pub max_pages: Option<u32>,
    /// A lower input size limit, in bytes.
    pub max_input_bytes: Option<u64>,
    /// Save the document's images as files (default true). When false the
    /// image references are dropped from the Markdown.
    pub save_images: Option<bool>,
}

/// Why a conversion did not produce Markdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DocConvertError {
    /// No such file, or its bytes are gone from storage.
    NotFound,
    /// The input or its page count is over a limit, or it is a ZIP bomb.
    TooLarge,
    /// A PDF without a text layer: its own outcome, the file needs OCR.
    NeedsOcr,
    /// Not a valid document of its kind, or the converter failed on it.
    Malformed(String),
    /// A file type the converter does not handle.
    Unsupported,
    /// The conversion ran past the time limit and was abandoned.
    TimedOut,
}

impl DocConvertError {
    /// The short code a plugin receives.
    pub fn code(&self) -> &'static str {
        match self {
            Self::NotFound => "not-found",
            Self::TooLarge => "too-large",
            Self::NeedsOcr => "needs-ocr",
            Self::Malformed(_) => "malformed",
            Self::Unsupported => "unsupported",
            Self::TimedOut => "timed-out",
        }
    }
}

impl std::fmt::Display for DocConvertError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed(why) => write!(f, "malformed: {why}"),
            other => f.write_str(other.code()),
        }
    }
}

impl std::error::Error for DocConvertError {}

impl From<ConvertError> for DocConvertError {
    fn from(e: ConvertError) -> Self {
        match e {
            ConvertError::TooLarge | ConvertError::ZipBomb | ConvertError::TooManyPages(_) => {
                Self::TooLarge
            }
            ConvertError::Malformed(why) => Self::Malformed(why),
            ConvertError::Unsupported(_) => Self::Unsupported,
            ConvertError::NeedsOcr => Self::NeedsOcr,
        }
    }
}

/// A converted file.
#[derive(Debug, Clone, Serialize)]
pub struct DocConversion {
    /// The document as Markdown, its images pointing at the saved files.
    pub markdown: String,
    /// The `file_managed` ids of the saved images, in document order.
    pub images: Vec<Uuid>,
    /// How the conversion went.
    pub report: Report,
}

/// The conversion service.
pub struct DocConvertService {
    pool: PgPool,
    files: Arc<FileService>,
}

impl DocConvertService {
    /// A service over `pool` and the file service.
    pub fn new(pool: PgPool, files: Arc<FileService>) -> Self {
        Self { pool, files }
    }

    /// The settings in force: the site config, or the defaults for a missing
    /// or unreadable key.
    pub async fn settings(&self) -> DocConvertSettings {
        let network = self.read_settings(None).await;
        // A hosted blog may tighten the network's limits, never loosen them.
        match crate::tenant_scope::job_tenant() {
            Some(tenant) => {
                let own = self.read_settings(Some(tenant)).await;
                DocConvertSettings {
                    max_input_bytes: network.max_input_bytes.min(own.max_input_bytes),
                    max_pages: network.max_pages.min(own.max_pages),
                    time_limit_secs: network.time_limit_secs.min(own.time_limit_secs),
                }
            }
            None => network,
        }
    }

    async fn read_settings(&self, tenant: Option<Uuid>) -> DocConvertSettings {
        let found = match tenant {
            None => crate::models::SiteConfig::get(&self.pool, SETTINGS_KEY).await,
            Some(t) => crate::models::SiteConfig::get_for_tenant(&self.pool, SETTINGS_KEY, t).await,
        };
        match found {
            Ok(Some(value)) => serde_json::from_value(value).unwrap_or_else(|e| {
                tracing::warn!(error = %e, "doc_convert settings are unreadable; using defaults");
                DocConvertSettings::default()
            }),
            Ok(None) => DocConvertSettings::default(),
            Err(e) => {
                tracing::warn!(error = %e, "failed to read doc_convert settings; using defaults");
                DocConvertSettings::default()
            }
        }
    }

    /// Convert the stored file `file_id` to Markdown.
    ///
    /// # Errors
    ///
    /// A [`DocConvertError`]; storage and database failures are reported as
    /// [`DocConvertError::NotFound`] after being logged.
    pub async fn convert_file(
        &self,
        file_id: Uuid,
        options: &ConvertOptions,
    ) -> Result<DocConversion, DocConvertError> {
        let settings = self.settings().await;
        self.convert_file_with(file_id, options, &settings).await
    }

    /// [`Self::convert_file`] with the settings given.
    pub async fn convert_file_with(
        &self,
        file_id: Uuid,
        options: &ConvertOptions,
        settings: &DocConvertSettings,
    ) -> Result<DocConversion, DocConvertError> {
        let file = match self.files.get(file_id).await {
            Ok(Some(file)) => file,
            Ok(None) => return Err(DocConvertError::NotFound),
            Err(e) => {
                tracing::warn!(error = %e, %file_id, "doc convert: file lookup failed");
                return Err(DocConvertError::NotFound);
            }
        };
        let kind = expected_kind(&file.filemime).ok_or(DocConvertError::Unsupported)?;

        let mut limits = Limits {
            max_input_bytes: settings.max_input_bytes,
            max_pages: settings.max_pages,
            ..Limits::default()
        };
        if let Some(n) = options.max_input_bytes {
            limits.max_input_bytes = limits.max_input_bytes.min(n);
        }
        if let Some(n) = options.max_pages {
            limits.max_pages = limits.max_pages.min(n);
        }
        // The stored size is known before any byte is read.
        if u64::try_from(file.filesize).unwrap_or(0) > limits.max_input_bytes {
            return Err(DocConvertError::TooLarge);
        }

        let bytes = match self.files.storage().read(&file.uri).await {
            Ok(bytes) => bytes,
            Err(e) => {
                tracing::warn!(error = %e, %file_id, "doc convert: reading the file failed");
                return Err(DocConvertError::NotFound);
            }
        };
        // The bytes decide, as well as the stored type: a file whose content
        // is another kind than its type says is not converted as either.
        if trovato_doc_convert::detect(&bytes, &file.filename) != Some(kind) {
            return Err(DocConvertError::Unsupported);
        }

        let limit = Duration::from_secs(settings.time_limit_secs.max(1));
        let conversion = run_limited(limit, move || {
            trovato_doc_convert::convert(&bytes, kind, &limits)
        })
        .await?
        .map_err(DocConvertError::from)?;

        let save = options.save_images.unwrap_or(true);
        let tenant = self.source_tenant(file_id).await;
        let mut report = conversion.report;
        let (markdown, images) = self
            .save_images(
                &file,
                tenant,
                conversion.markdown,
                conversion.images,
                save,
                &mut report,
            )
            .await;
        Ok(DocConversion {
            markdown,
            images,
            report,
        })
    }

    /// Save each image as a permanent file of the source's owner and point the
    /// Markdown at it. An image that cannot be saved (a type the site does not
    /// accept, a failed write) is dropped from the Markdown, never left as a
    /// broken reference.
    /// Delete saved images a caller will never receive (a result that could
    /// not be delivered), so a failed call leaves no files behind.
    pub async fn discard_images(&self, ids: &[Uuid]) {
        for id in ids {
            if let Err(e) = self.files.delete(*id).await {
                tracing::warn!(error = %e, file_id = %id, "doc convert: discarding an image failed");
            }
        }
    }

    /// The tenant owning the source file, so its images belong to the same blog
    /// even when a network wide job (no scope) runs the conversion.
    async fn source_tenant(&self, file_id: Uuid) -> Uuid {
        sqlx::query_scalar("SELECT tenant_id FROM file_managed WHERE id = $1")
            .bind(file_id)
            .fetch_optional(&self.pool)
            .await
            .ok()
            .flatten()
            .unwrap_or_else(crate::tenant_scope::write_tenant)
    }

    async fn save_images(
        &self,
        source: &FileInfo,
        tenant: Uuid,
        mut markdown: String,
        images: Vec<trovato_doc_convert::ExtractedImage>,
        save: bool,
        report: &mut trovato_doc_convert::Report,
    ) -> (String, Vec<Uuid>) {
        let mut saved = Vec::new();
        for image in images {
            let target = if save {
                match self
                    .files
                    .store(crate::file::StoreFile {
                        id: Uuid::now_v7(),
                        owner_id: source.owner_id,
                        filename: &image.name,
                        mime_type: &image.mime,
                        data: &image.bytes,
                        status: FileStatus::Permanent,
                        alt_text: None,
                        tenant_id: Some(tenant),
                        metadata: crate::file::MetadataChoice::SiteDefault,
                    })
                    .await
                {
                    Ok(stored) => {
                        saved.push(stored.id);
                        Some(stored.url)
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, image = %image.name, "doc convert: image not saved");
                        report.warnings.push(format!(
                            "image {} could not be saved and was left out",
                            image.name
                        ));
                        None
                    }
                }
            } else {
                None
            };
            markdown = rewrite_image(&markdown, &image.name, target.as_deref());
        }
        (markdown, saved)
    }
}

/// The kind a stored MIME type promises, `None` for a type not converted.
fn expected_kind(mime: &str) -> Option<DocKind> {
    match mime {
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => {
            Some(DocKind::Docx)
        }
        "application/vnd.oasis.opendocument.text" => Some(DocKind::Odt),
        "application/pdf" => Some(DocKind::Pdf),
        "text/plain" => Some(DocKind::PlainText),
        _ => None,
    }
}

/// Run `work` on a blocking thread and wait at most `limit` for it.
///
/// A panic comes back as [`DocConvertError::Malformed`]. A closure still
/// running at the limit is abandoned: its thread cannot be stopped, but
/// nothing waits for it and its result is dropped, and the caller gets
/// [`DocConvertError::TimedOut`].
pub(crate) async fn run_limited<T, F>(limit: Duration, work: F) -> Result<T, DocConvertError>
where
    T: Send + 'static,
    F: FnOnce() -> T + Send + 'static,
{
    let handle = tokio::task::spawn_blocking(move || {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
    });
    match tokio::time::timeout(limit, handle).await {
        Err(_) => Err(DocConvertError::TimedOut),
        Ok(Err(join)) => Err(DocConvertError::Malformed(format!(
            "the converter stopped: {join}"
        ))),
        Ok(Ok(Err(_panic))) => Err(DocConvertError::Malformed(
            "the converter failed on this document".to_string(),
        )),
        Ok(Ok(Ok(value))) => Ok(value),
    }
}

/// Point the Markdown image whose reference is `name` at `url`, or remove the
/// image when `url` is `None`. Only `![alt](name)` is touched: the `![` must
/// belong to this very bracket pair, so an ordinary link or text between two
/// images is never taken for part of one.
pub(crate) fn rewrite_image(markdown: &str, name: &str, url: Option<&str>) -> String {
    let needle = format!("]({name})");
    let mut out = String::with_capacity(markdown.len());
    let mut rest = markdown;
    while let Some(at) = rest.find(&needle) {
        let end = at + needle.len();
        match image_open(&rest[..at]) {
            Some(open) => {
                out.push_str(&rest[..open]);
                if let Some(url) = url {
                    out.push_str(&rest[open..at]);
                    out.push_str("](");
                    out.push_str(url);
                    out.push(')');
                }
            }
            None => out.push_str(&rest[..end]),
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// The offset of the `![` that opens the bracket closed at the end of
/// `before`, or `None` when that bracket opens a plain link or is not matched
/// within its line.
fn image_open(before: &str) -> Option<usize> {
    let mut depth = 0usize;
    for (i, c) in before.char_indices().rev() {
        match c {
            '\n' => return None,
            ']' => depth += 1,
            '[' if depth > 0 => depth -= 1,
            '[' => return (i > 0 && before.as_bytes()[i - 1] == b'!').then(|| i - 1),
            _ => {}
        }
    }
    None
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn rewrite_points_an_image_at_its_url() {
        let md = "Intro\n\n![a chart](image1.png)\n\nand ![](image1.png) again";
        assert_eq!(
            rewrite_image(md, "image1.png", Some("/files/x.png")),
            "Intro\n\n![a chart](/files/x.png)\n\nand ![](/files/x.png) again"
        );
    }

    #[test]
    fn rewrite_removes_an_image_that_was_not_saved() {
        let md = "A ![alt](image2.png) B";
        assert_eq!(rewrite_image(md, "image2.png", None), "A  B");
    }

    #[test]
    fn rewrite_leaves_a_link_that_is_not_an_image() {
        let md = "[text](image1.png)";
        assert_eq!(rewrite_image(md, "image1.png", Some("/u")), md);
    }

    #[test]
    fn rewrite_touches_only_the_image_between_a_link_and_images() {
        let md = "![first](a.png) text [link](b.png) ![second](b.png)";
        assert_eq!(
            rewrite_image(md, "b.png", Some("/u")),
            "![first](a.png) text [link](b.png) ![second](/u)"
        );
        assert_eq!(
            rewrite_image(md, "b.png", None),
            "![first](a.png) text [link](b.png) "
        );
    }

    #[test]
    fn settings_default_to_the_crate_limits_and_sixty_seconds() {
        let s = DocConvertSettings::default();
        assert_eq!(s.max_input_bytes, 10 * 1024 * 1024);
        assert_eq!(s.max_pages, 500);
        assert_eq!(s.time_limit_secs, 60);
        let s: DocConvertSettings = serde_json::from_str(r#"{"time_limit_secs": 5}"#).unwrap();
        assert_eq!(s.time_limit_secs, 5);
        assert_eq!(s.max_pages, 500);
    }

    #[tokio::test]
    async fn a_panic_becomes_an_error() {
        let r: Result<(), _> = run_limited(Duration::from_secs(5), || panic!("boom")).await;
        assert!(matches!(r, Err(DocConvertError::Malformed(_))), "{r:?}");
    }

    #[tokio::test]
    async fn a_hung_converter_is_abandoned_and_reported() {
        let (release, held) = std::sync::mpsc::channel::<()>();
        let r = run_limited(Duration::from_millis(100), move || {
            let _ = held.recv_timeout(Duration::from_secs(30));
        })
        .await;
        assert_eq!(r, Err(DocConvertError::TimedOut));
        let _ = release.send(());
    }

    #[tokio::test]
    async fn a_finished_conversion_returns_its_value() {
        assert_eq!(run_limited(Duration::from_secs(5), || 7).await, Ok(7));
    }

    #[test]
    fn needs_ocr_is_its_own_outcome() {
        let e = DocConvertError::from(ConvertError::NeedsOcr);
        assert_eq!(e, DocConvertError::NeedsOcr);
        assert_eq!(e.code(), "needs-ocr");
    }
}
