//! Pure Rust conversion of documents to Markdown.
//!
//! [`convert`] turns DOCX, ODT, HTML and plain text bytes into Markdown, the
//! images the document carries and a quality [`Report`], inside the hard
//! [`Limits`]. The crate reads bytes and returns values: it touches no
//! database, no network, no clock and no file, and it never panics on
//! malformed input.

mod docx;
mod html;
mod model;
mod odt;
mod pdf;
mod pdf_layout;
mod text;
mod xml;
mod zipread;

use std::fmt;

use serde::Serialize;

/// The document formats the converter knows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum DocKind {
    /// Office Open XML word processing (`.docx`).
    Docx,
    /// OpenDocument text (`.odt`).
    Odt,
    /// HTML.
    Html,
    /// Plain text.
    PlainText,
    /// PDF with a text layer.
    Pdf,
}

impl fmt::Display for DocKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            DocKind::Docx => "DOCX",
            DocKind::Odt => "ODT",
            DocKind::Html => "HTML",
            DocKind::PlainText => "plain text",
            DocKind::Pdf => "PDF",
        })
    }
}

/// Hard limits on a conversion.
#[derive(Debug, Clone)]
pub struct Limits {
    /// Largest accepted input, in bytes (default 10 MiB).
    pub max_input_bytes: u64,
    /// Largest total inflated size of a ZIP container (default 100 MiB).
    pub max_uncompressed_bytes: u64,
    /// Most entries in a ZIP container (default 2000).
    pub max_zip_entries: usize,
    /// Largest uncompressed to compressed ratio of any ZIP entry (default 100).
    pub max_compression_ratio: u64,
    /// Most pages a paginated format may have (default 500).
    pub max_pages: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_input_bytes: 10 * 1024 * 1024,
            max_uncompressed_bytes: 100 * 1024 * 1024,
            max_zip_entries: 2000,
            max_compression_ratio: 100,
            max_pages: 500,
        }
    }
}

/// An image carried by a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtractedImage {
    /// A safe file name, the one the Markdown refers to.
    pub name: String,
    /// The MIME type, from the file extension.
    pub mime: String,
    /// The image bytes, as stored in the document.
    pub bytes: Vec<u8>,
}

/// How the conversion went.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Report {
    /// Page count, when the format has pages.
    pub pages: Option<u32>,
    /// Words in the Markdown.
    pub words: u64,
    /// What was lost or degraded.
    pub warnings: Vec<String>,
}

/// The result of a conversion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conversion {
    /// The document as Markdown.
    pub markdown: String,
    /// Images the Markdown refers to by name.
    pub images: Vec<ExtractedImage>,
    /// The quality report.
    pub report: Report,
}

/// Why a conversion failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConvertError {
    /// The input is larger than `max_input_bytes`.
    TooLarge,
    /// A ZIP container exceeds the entry, size or ratio limits.
    ZipBomb,
    /// The input is not a valid document of its kind.
    Malformed(String),
    /// The format is recognised but not converted.
    Unsupported(DocKind),
    /// A paginated document has more pages than `max_pages` (the limit).
    TooManyPages(u32),
    /// The document has no text layer and would need OCR.
    NeedsOcr,
}

impl fmt::Display for ConvertError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ConvertError::TooLarge => f.write_str("input is larger than the size limit"),
            ConvertError::ZipBomb => {
                f.write_str("archive exceeds the entry, size or compression ratio limits")
            }
            ConvertError::Malformed(m) => write!(f, "malformed document: {m}"),
            ConvertError::Unsupported(k) => write!(f, "{k} conversion is not supported"),
            ConvertError::TooManyPages(n) => write!(f, "document has more than {n} pages"),
            ConvertError::NeedsOcr => f.write_str("document has no text layer and needs OCR"),
        }
    }
}

impl std::error::Error for ConvertError {}

/// Identify a document from its bytes and file name.
///
/// Magic bytes win over the extension: a ZIP is a DOCX when it holds
/// `word/document.xml` and an ODT when its `mimetype` entry says so or it
/// holds `content.xml`. The extension decides only the text formats, which
/// have no magic. Returns `None` for anything else.
pub fn detect(bytes: &[u8], filename: &str) -> Option<DocKind> {
    let ext = filename
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or_default()
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    if bytes.starts_with(b"%PDF-") {
        return Some(DocKind::Pdf);
    }
    if bytes.starts_with(b"PK\x03\x04") || bytes.starts_with(b"PK\x05\x06") {
        return detect_zip(bytes);
    }
    match ext.as_str() {
        "html" | "htm" | "xhtml" => return Some(DocKind::Html),
        "txt" | "text" | "md" | "markdown" => return Some(DocKind::PlainText),
        _ => {}
    }
    let head = &bytes[..bytes.len().min(2048)];
    let lower = String::from_utf8_lossy(head).to_ascii_lowercase();
    let t = lower.trim_start_matches(['\u{feff}', ' ', '\n', '\r', '\t']);
    if t.starts_with("<!doctype html") || t.starts_with("<html") {
        return Some(DocKind::Html);
    }
    if ext.is_empty() && !head.contains(&0) && utf8_prefix_ok(head) {
        return Some(DocKind::PlainText);
    }
    None
}

/// Whether bytes are UTF-8, allowing a character cut off at the end.
fn utf8_prefix_ok(b: &[u8]) -> bool {
    match std::str::from_utf8(b) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none(),
    }
}

fn detect_zip(bytes: &[u8]) -> Option<DocKind> {
    // Only the central directory and the stored `mimetype` entry are read,
    // so nothing is inflated before `convert` checks the limits.
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).ok()?;
    if zip.index_for_name("word/document.xml").is_some() {
        return Some(DocKind::Docx);
    }
    if let Some(idx) = zip.index_for_name("mimetype")
        && let Ok(f) = zip.by_index_raw(idx)
        && f.compression() == zip::CompressionMethod::Stored
    {
        use std::io::Read;
        let mut buf = Vec::new();
        // A declared type decides: a spreadsheet or presentation also holds
        // `content.xml` but is not text. ODF stores this entry uncompressed.
        let ok = f.take(256).read_to_end(&mut buf).is_ok()
            && buf.starts_with(b"application/vnd.oasis.opendocument.text");
        return ok.then_some(DocKind::Odt);
    }
    if zip.index_for_name("content.xml").is_some() {
        return Some(DocKind::Odt);
    }
    None
}

/// Convert a document to Markdown inside the limits.
///
/// # Errors
///
/// [`ConvertError::TooLarge`] when the input exceeds `max_input_bytes`
/// (checked before any parsing), [`ConvertError::ZipBomb`] when a ZIP
/// container breaks its limits, [`ConvertError::Malformed`] when the bytes
/// are not a valid document, [`ConvertError::TooManyPages`] and [`ConvertError::NeedsOcr`] for a PDF over the page limit or without a text layer.
pub fn convert(bytes: &[u8], kind: DocKind, limits: &Limits) -> Result<Conversion, ConvertError> {
    if bytes.len() as u64 > limits.max_input_bytes {
        return Err(ConvertError::TooLarge);
    }
    let mut pages = None;
    let mut doc = match kind {
        DocKind::Docx => docx::read(bytes, limits)?,
        DocKind::Odt => odt::read(bytes, limits)?,
        DocKind::Html => html::read(bytes)?,
        DocKind::PlainText => text::read(bytes),
        DocKind::Pdf => {
            // A dependency that panics on hostile bytes must not take the caller down.
            let (d, n) = std::panic::catch_unwind(|| pdf::read(bytes, limits))
                .unwrap_or_else(|_| Err(ConvertError::Malformed("unreadable PDF".into())))?;
            pages = Some(n);
            d
        }
    };
    doc.cap_tables();
    let markdown = model::render(&doc);
    let words = model::count_words(&markdown);
    Ok(Conversion {
        markdown,
        images: doc.images,
        report: Report {
            pages,
            words,
            warnings: doc.warnings,
        },
    })
}

/// A file name that is safe to write: the last path component only, with
/// anything outside letters, digits, `.`, `-` and `_` replaced.
pub(crate) fn safe_name(raw: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') {
                c
            } else {
                '_'
            }
        })
        .collect();
    let cleaned = cleaned.trim_start_matches('.').to_string();
    if cleaned.is_empty() {
        "image".to_string()
    } else {
        cleaned.chars().take(100).collect()
    }
}

/// The MIME type for an image file name, from its extension.
pub(crate) fn image_mime(name: &str) -> String {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase());
    match ext.as_deref() {
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("bmp") => "image/bmp",
        Some("tif" | "tiff") => "image/tiff",
        Some("svg") => "image/svg+xml",
        Some("emf") => "image/emf",
        Some("wmf") => "image/wmf",
        _ => "application/octet-stream",
    }
    .to_string()
}

/// Which images a document has stored, indexed so that naming and finding a
/// repeated source stay cheap however many images there are.
#[derive(Default)]
pub(crate) struct ImageIndex {
    by_source: std::collections::HashMap<String, String>,
    names: std::collections::HashSet<String>,
    /// The last suffix tried for a clashing name, so the search resumes.
    last_suffix: std::collections::HashMap<String, usize>,
    /// Sources that failed to read, so a corrupt image is inflated once.
    failed: std::collections::HashSet<String>,
}

impl ImageIndex {
    /// The stored name for a source path, when it was already added.
    pub(crate) fn name_of(&self, source: &str) -> Option<&str> {
        self.by_source.get(source).map(String::as_str)
    }

    /// Whether a read of this source already failed.
    pub(crate) fn has_failed(&self, source: &str) -> bool {
        self.failed.contains(source)
    }

    /// Remember that a read of this source failed.
    pub(crate) fn mark_failed(&mut self, source: &str) {
        self.failed.insert(source.to_string());
    }
}

/// Add an image to a list, returning the name the Markdown should use.
/// The same source path is stored once; a clashing name gets a suffix.
pub(crate) fn add_image(
    images: &mut Vec<ExtractedImage>,
    index: &mut ImageIndex,
    source: &str,
    bytes: Vec<u8>,
) -> String {
    if let Some(n) = index.name_of(source) {
        return n.to_string();
    }
    let base = safe_name(source);
    let mut name = base.clone();
    if index.names.contains(&name) {
        let counter = index.last_suffix.entry(base.clone()).or_insert(1);
        loop {
            *counter += 1;
            name = match base.rsplit_once('.') {
                Some((stem, ext)) => format!(
                    "{}-{counter}.{ext}",
                    stem.trim_end_matches(char::is_numeric)
                        .trim_end_matches('-')
                ),
                None => format!("{base}-{counter}"),
            };
            if !index.names.contains(&name) {
                break;
            }
        }
    }
    images.push(ExtractedImage {
        mime: image_mime(&name),
        name: name.clone(),
        bytes,
    });
    index.names.insert(name.clone());
    index.by_source.insert(source.to_string(), name.clone());
    name
}
