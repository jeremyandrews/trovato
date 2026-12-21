//! Image style service for on-demand derivative generation.
//!
//! Loads style configuration from DB, applies effect chains
//! (scale, crop, resize, desaturate). The route stores each derivative through
//! the file store, at [`derivative_uri`].
//!
//! Every derivative address the kernel builds carries the version of the
//! effects it is made with (`/files/styles/<style>.<version>/<path>`,
//! [`version`]), and the derivative is stored under that same versioned name,
//! so an edited style makes new files at new addresses and a year long public
//! cache never serves the old bytes for the new style. A dot can never be part
//! of a style's name (`routes::image_style::is_style_name`), so the
//! version never reads as part of one.
//!
//! The stored styles and the image sets ([`super::image_set`]) are held in
//! memory ([`reload`]), loaded at startup and on every server when one changes
//! (the `ImageStyles` cache generation), so building an address costs no
//! query and the derivative route reads no table.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::{Arc, LazyLock, RwLock};

use anyhow::{Context, Result};
use image::DynamicImage;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tokio::sync::Semaphore;
use tracing::debug;
use uuid::Uuid;

use super::image_set::ImageSet;

/// Maximum allowed dimension (width or height) for image effects.
/// Prevents CPU-DoS from styles requesting e.g. 100000x100000 output.
pub const MAX_DIMENSION: u32 = 4096;

/// Maximum input file size for image processing (50 MB).
const MAX_INPUT_SIZE: usize = 50 * 1024 * 1024;

/// Maximum concurrent image processing operations.
/// Prevents CPU exhaustion from many simultaneous derivative requests.
const MAX_CONCURRENT_PROCESSING: usize = 4;

/// How derivatives are encoded, as part of every style's [`version`]: raised
/// when the encoder changes what it writes for the same effects, so every
/// derivative is made again at a new address. `2` keeps the original's format
/// when a style names none (a PNG stays a PNG) and sets the encoder qualities.
const ENCODER_VERSION: &str = "2";

/// The JPEG quality derivatives are written at.
const JPEG_QUALITY: u8 = 82;

/// The AVIF encoder speed (1 slowest, 10 fastest) and quality.
const AVIF_SPEED: u8 = 8;
/// See [`AVIF_SPEED`].
const AVIF_QUALITY: u8 = 70;

/// Image style definition.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize, sqlx::FromRow)]
pub struct ImageStyle {
    /// The row's id.
    pub id: Uuid,
    /// The machine name, the first part of the style segment of a URL.
    pub name: String,
    /// The label shown to people.
    pub label: String,
    /// The effect chain, a JSON array of [`ImageEffect`].
    pub effects: serde_json::Value,
    /// When it was made, Unix seconds.
    pub created: i64,
    /// When it last changed, Unix seconds.
    pub changed: i64,
}

impl ImageStyle {
    /// Its effect chain, parsed.
    ///
    /// # Errors
    ///
    /// When the stored effects are not a list of effects.
    pub fn parsed_effects(&self) -> Result<Vec<ImageEffect>> {
        parse_effects(&self.effects)
    }
}

/// A single image effect in a style's effect chain.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ImageEffect {
    /// `scale`, `crop`, `resize` or `desaturate`.
    #[serde(rename = "type")]
    pub effect_type: String,
    /// The width the effect makes, when it has one.
    pub width: Option<u32>,
    /// The height the effect makes, when it has one.
    pub height: Option<u32>,
    /// Output format override. If `None`, the derivative keeps the
    /// original's format ([`output_format`]).
    /// Supported values: `"jpeg"`, `"png"`, `"webp"`, `"avif"`.
    #[serde(default)]
    pub output_format: Option<String>,
}

/// The effects a style may chain, in the order the admin offers them.
pub const EFFECT_TYPES: [&str; 4] = ["scale", "crop", "resize", "desaturate"];

/// Parse a stored effect chain.
///
/// # Errors
///
/// When `value` is not a list of effects.
pub fn parse_effects(value: &serde_json::Value) -> Result<Vec<ImageEffect>> {
    serde_json::from_value(value.clone()).context("failed to parse image effects")
}

/// A format a derivative is written in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Format {
    /// AVIF.
    Avif,
    /// WebP (lossless: the encoder the kernel has writes no lossy WebP).
    Webp,
    /// JPEG.
    Jpeg,
    /// PNG.
    Png,
}

impl Format {
    /// Every format, in the order the admin lists them.
    pub const ALL: [Format; 4] = [Format::Avif, Format::Webp, Format::Jpeg, Format::Png];

    /// The token a style, a set and a URL name the format by.
    pub fn token(self) -> &'static str {
        match self {
            Format::Avif => "avif",
            Format::Webp => "webp",
            Format::Jpeg => "jpeg",
            Format::Png => "png",
        }
    }

    /// The format a token names (`jpg` is `jpeg`).
    pub fn parse(token: &str) -> Option<Format> {
        match token {
            "avif" => Some(Format::Avif),
            "webp" => Some(Format::Webp),
            "jpeg" | "jpg" => Some(Format::Jpeg),
            "png" => Some(Format::Png),
            _ => None,
        }
    }

    /// The content type a derivative in this format is served as.
    pub fn mime(self) -> &'static str {
        match self {
            Format::Avif => "image/avif",
            Format::Webp => "image/webp",
            Format::Jpeg => "image/jpeg",
            Format::Png => "image/png",
        }
    }

    /// The format a derivative keeps from an original at `path`, by its
    /// extension: JPEG, PNG, WebP and AVIF are kept; a GIF (which may hold
    /// transparency) becomes PNG; anything else is `None`.
    pub fn of_path(path: &str) -> Option<Format> {
        let file = path.rsplit('/').next().unwrap_or(path);
        let (_, ext) = file.rsplit_once('.')?;
        match ext.to_ascii_lowercase().as_str() {
            "gif" => Some(Format::Png),
            other => Format::parse(other),
        }
    }

    /// The format a derivative keeps from an original of content type
    /// `mime`, as [`Format::of_path`] does from its extension.
    pub fn of_mime(mime: &str) -> Option<Format> {
        match mime {
            "image/jpeg" | "image/jpg" | "image/pjpeg" => Some(Format::Jpeg),
            "image/png" | "image/gif" => Some(Format::Png),
            "image/webp" => Some(Format::Webp),
            "image/avif" => Some(Format::Avif),
            _ => None,
        }
    }
}

/// The format a derivative of the original at `original_path` made with
/// `effects` is written in, and so served as: the last effect that names a
/// format, else the original's own (a PNG stays a PNG, with its
/// transparency), else JPEG.
pub fn output_format(effects: &[ImageEffect], original_path: &str) -> Format {
    effects
        .iter()
        .rev()
        .find_map(|e| e.output_format.as_deref().and_then(Format::parse))
        .or_else(|| Format::of_path(original_path))
        .unwrap_or(Format::Jpeg)
}

/// The version of an effect chain: the first eight hex digits of a SHA-256
/// of the chain and the encoder version. Equal chains have equal versions;
/// any change to an effect, its settings or its format gives a new one.
pub fn version(effects: &[ImageEffect]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(ENCODER_VERSION.as_bytes());
    hasher.update(b"\n");
    // A list of plain structs always serialises.
    hasher.update(
        serde_json::to_string(effects)
            .unwrap_or_default()
            .as_bytes(),
    );
    hex::encode(&hasher.finalize()[..4])
}

/// Whether `text` can be a [`version`]: eight lowercase hex digits.
pub fn is_version(text: &str) -> bool {
    text.len() == 8
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A URL's style segment split into the style's name and the version it
/// asks for: `thumbnail.3fa9c2d1` is `("thumbnail", Some("3fa9c2d1"))`, and
/// an unversioned `thumbnail` (the addresses before versions) is
/// `("thumbnail", None)`. `None` for a segment that is neither.
pub fn split_segment(segment: &str) -> Option<(&str, Option<&str>)> {
    let (name, version) = match segment.split_once('.') {
        Some((name, version)) => (name, Some(version)),
        None => (segment, None),
    };
    if !crate::routes::image_style::is_style_name(name) {
        return None;
    }
    match version {
        Some(v) if !is_version(v) => None,
        _ => Some((name, version)),
    }
}

/// `path` as it is written in an address: each segment percent encoded, the
/// `/` between them kept, so a file named with a space, a comma, `#` or `?`
/// is one address in a `srcset` and a `Location`, and the route reads the
/// same path back.
pub fn encode_path(path: &str) -> String {
    path.split('/')
        .map(|segment| urlencoding::encode(segment).into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// The style segment of `name` at `version`: `<name>.<version>`.
pub fn segment(name: &str, version: &str) -> String {
    format!("{name}.{version}")
}

/// The file store URI of `original_path`'s derivative under the style
/// segment `segment` (versioned, `<style>.<version>`):
/// `local://styles/<segment>/<path>`, beside the originals, so with an S3
/// store every server shares one copy, and with a directory it is the same
/// tree the disk cache always used (`UPLOADS_DIR/styles/...`). The `/files/`
/// route never serves this tree (`is_original_upload_path`); derivatives are
/// served only by the image style route, which checks access against the
/// original.
pub fn derivative_uri(segment: &str, original_path: &str) -> String {
    format!("local://styles/{segment}/{original_path}")
}

/// The address `original_path` is served at in the style `style_name`, or
/// `None` when `style_name` cannot be a style's machine name or
/// `original_path` is empty. A style the kernel can resolve
/// ([`resolve`]) is addressed at its current version,
/// `/files/styles/<style>.<version>/<path>`; one it cannot (not loaded yet)
/// unversioned, `/files/styles/<style>/<path>`, which the route still serves.
/// The route checks access against the original on every request, so the
/// address shows nothing its original would not.
pub fn derivative_url(style_name: &str, original_path: &str) -> Option<String> {
    if !crate::routes::image_style::is_style_name(style_name) || original_path.is_empty() {
        return None;
    }
    Some(match resolve(style_name) {
        Some(resolved) => format!(
            "/files/styles/{}/{}",
            segment(style_name, &resolved.version),
            encode_path(original_path)
        ),
        None => format!("/files/styles/{style_name}/{}", encode_path(original_path)),
    })
}

/// The URL a template shows the file `file` at in the image style `style`
/// (`image_style_url(file=..., style=...)`): `file` is a resolved file entry
/// (`{url, path, mime, ...}`, as `referenced_files` and the files of
/// `referenced_items` carry). The style's derivative address for an image
/// with a place in the file store, and the file's own `url` otherwise: no
/// style named, a style name that cannot be one, or a file that is not an
/// image. Empty when the entry has no `url`.
pub fn style_url_for_entry(file: &serde_json::Value, style: Option<&str>) -> String {
    let url = file.get("url").and_then(|v| v.as_str()).unwrap_or("");
    let is_image = file
        .get("mime")
        .and_then(|v| v.as_str())
        .is_some_and(|m| m.starts_with("image/"));
    match (
        style.map(str::trim).filter(|s| !s.is_empty()),
        file.get("path").and_then(|v| v.as_str()),
    ) {
        (Some(style), Some(path)) if is_image => {
            derivative_url(style, path).unwrap_or_else(|| url.to_string())
        }
        _ => url.to_string(),
    }
}

// ---------------------------------------------------------------------------
// The registry
// ---------------------------------------------------------------------------

/// Whether this process makes derivatives: set when the image styles plugin
/// was enabled at boot. The `responsive_image` filter reads it, having no
/// state of its own, to draw the original alone without the plugin.
static SERVING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Say whether this process makes derivatives ([`serving`]).
pub fn set_serving(serving: bool) {
    SERVING.store(serving, std::sync::atomic::Ordering::Relaxed);
}

/// Whether this process makes derivatives: the image styles plugin was
/// enabled when it started.
pub fn serving() -> bool {
    SERVING.load(std::sync::atomic::Ordering::Relaxed)
}

/// The stored styles and sets, by name.
#[derive(Debug, Default)]
struct Registry {
    styles: HashMap<String, ImageStyle>,
    sets: HashMap<String, ImageSet>,
}

static REGISTRY: LazyLock<RwLock<Arc<Registry>>> =
    LazyLock::new(|| RwLock::new(Arc::new(Registry::default())));

fn snapshot() -> Arc<Registry> {
    match REGISTRY.read() {
        Ok(guard) => guard.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

/// Put `styles` and `sets` in the registry, replacing what it held.
pub fn replace(styles: Vec<ImageStyle>, sets: Vec<ImageSet>) {
    let registry = Arc::new(Registry {
        styles: styles.into_iter().map(|s| (s.name.clone(), s)).collect(),
        sets: sets.into_iter().map(|s| (s.name.clone(), s)).collect(),
    });
    match REGISTRY.write() {
        Ok(mut guard) => *guard = registry,
        Err(poisoned) => *poisoned.into_inner() = registry,
    }
}

/// Every stored style, from the database. A database the image styles
/// plugin has not installed its table in has none.
///
/// # Errors
///
/// When the query fails for another reason.
pub async fn list_styles(pool: &PgPool) -> Result<Vec<ImageStyle>> {
    match sqlx::query_as::<_, ImageStyle>(
        "SELECT id, name, label, effects, created, changed FROM image_style ORDER BY name",
    )
    .fetch_all(pool)
    .await
    {
        Ok(rows) => Ok(rows),
        Err(e) if is_missing_table(&e) => Ok(Vec::new()),
        Err(e) => Err(anyhow::Error::new(e).context("failed to list image styles")),
    }
}

/// Whether `e` is Postgres saying a table does not exist (`42P01`).
pub(crate) fn is_missing_table(e: &sqlx::Error) -> bool {
    e.as_database_error()
        .and_then(|d| d.code())
        .is_some_and(|c| c == "42P01")
}

/// Load the stored styles and sets into the registry, on this server.
///
/// # Errors
///
/// When either table cannot be read; the registry is left as it was.
pub async fn reload(pool: &PgPool) -> Result<()> {
    // One reload at a time, each reading after the one before it put its
    // snapshot in: two saves at once would otherwise let the slower read,
    // taken before the other save committed, replace the newer snapshot.
    static RELOADING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _one = RELOADING.lock().await;
    let styles = list_styles(pool).await?;
    let sets = super::image_set::list(pool).await?;
    replace(styles, sets);
    Ok(())
}

/// Make every server use a changed style or set: reload here, bump the
/// generation the others watch, and purge the pages that drew with it.
pub async fn changed(pool: &PgPool, tags: Vec<String>) {
    if let Err(e) = reload(pool).await {
        tracing::warn!(error = %e, "failed to reload image styles after a change");
    }
    crate::cache::generation::bump(crate::cache::generation::CacheKind::ImageStyles);
    if !tags.is_empty() {
        crate::edge_cache::purge(tags);
    }
}

/// The stored style `name`, from the registry.
pub fn stored_style(name: &str) -> Option<ImageStyle> {
    snapshot().styles.get(name).cloned()
}

/// Every stored style, by name.
pub fn stored_styles() -> Vec<ImageStyle> {
    let mut styles: Vec<ImageStyle> = snapshot().styles.values().cloned().collect();
    styles.sort_by(|a, b| a.name.cmp(&b.name));
    styles
}

/// The image set `name`, from the registry.
pub fn image_set(name: &str) -> Option<ImageSet> {
    snapshot().sets.get(name).cloned()
}

/// Every image set, by name.
pub fn image_sets() -> Vec<ImageSet> {
    let mut sets: Vec<ImageSet> = snapshot().sets.values().cloned().collect();
    sets.sort_by(|a, b| a.name.cmp(&b.name));
    sets
}

/// A style name resolved to the effects that make it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    /// The style's effects.
    pub effects: Vec<ImageEffect>,
    /// Their [`version`].
    pub version: String,
}

impl Resolved {
    fn of(effects: Vec<ImageEffect>) -> Self {
        let version = version(&effects);
        Self { effects, version }
    }
}

/// The effects the style `name` is made with, without a query: a stored
/// style; else one width and format of an image set, `<set>_<width>_<format>`
/// (only a width the set lists); else a synthesised width, `w<width>` (the
/// original's format) or `w<width>_<format>`, 1 to 4096 pixels wide. `None`
/// for anything else, and for a stored style whose effects no longer parse.
pub fn resolve(name: &str) -> Option<Resolved> {
    let registry = snapshot();
    if let Some(style) = registry.styles.get(name) {
        return match style.parsed_effects() {
            Ok(effects) => Some(Resolved::of(effects)),
            Err(e) => {
                tracing::warn!(style = %name, error = %e, "stored image style does not parse");
                None
            }
        };
    }
    if let Some((set, width, format)) = super::image_set::split_style_name(name)
        && let Some(set) = registry.sets.get(set)
    {
        return set
            .serves_width(width)
            .then(|| Resolved::of(set.effects(width, format)));
    }
    synthesised_width(name).map(Resolved::of)
}

/// The effects of a synthesised width style: `w<N>` scales to N pixels wide
/// in the original's format, `w<N>_<format>` in that format. Only the one
/// spelling of each (no leading zero, the canonical format token, `jpeg`
/// never `jpg`), so one derivative is made and stored once, not once per
/// spelling.
fn synthesised_width(name: &str) -> Option<Vec<ImageEffect>> {
    let rest = name.strip_prefix('w')?;
    let (width, format) = match rest.split_once('_') {
        Some((width, token)) => (
            width,
            Some(Format::parse(token).filter(|f| f.token() == token)?),
        ),
        None => (rest, None),
    };
    if width.is_empty() || !width.bytes().all(|b| b.is_ascii_digit()) || width.starts_with('0') {
        return None;
    }
    let width: u32 = width.parse().ok()?;
    if width == 0 || width > MAX_DIMENSION {
        return None;
    }
    Some(vec![ImageEffect {
        effect_type: "scale".to_string(),
        width: Some(width),
        height: None,
        output_format: format.map(|f| f.token().to_string()),
    }])
}

/// Whether the kernel makes a style called `name` itself (a width, or a
/// width and format of a set), so a stored style may not take the name.
pub fn is_synthesised_name(name: &str) -> bool {
    synthesised_width(name).is_some() || super::image_set::split_style_name(name).is_some()
}

/// Image style service.
#[derive(Clone)]
pub struct ImageStyleService {
    pool: PgPool,
    /// Semaphore limiting concurrent image processing to prevent CPU exhaustion.
    processing_semaphore: Arc<Semaphore>,
}

impl ImageStyleService {
    /// Create a new image style service.
    pub fn new(pool: PgPool) -> Self {
        Self {
            pool,
            processing_semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_PROCESSING)),
        }
    }

    /// The database the styles are stored in.
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Acquire a processing permit. Returns an error if the semaphore is closed.
    ///
    /// Callers should hold the permit for the duration of image processing.
    pub async fn acquire_processing_permit(&self) -> Result<tokio::sync::SemaphorePermit<'_>> {
        self.processing_semaphore
            .acquire()
            .await
            .map_err(|_| anyhow::anyhow!("image processing semaphore closed"))
    }

    /// Load a style by name, from the database.
    pub async fn load_style(&self, name: &str) -> Result<Option<ImageStyle>> {
        let style = sqlx::query_as::<_, ImageStyle>(
            r#"
            SELECT id, name, label, effects, created, changed
            FROM image_style
            WHERE name = $1
            "#,
        )
        .bind(name)
        .fetch_optional(&self.pool)
        .await;

        match style {
            Ok(s) => Ok(s),
            Err(e) => {
                debug!(error = %e, "image_style table may not exist yet");
                Ok(None)
            }
        }
    }

    /// Generate a derivative image by applying the style's effect chain, in
    /// the format its effects name, else the original's (by its bytes).
    pub fn process_image(&self, original_bytes: &[u8], style: &ImageStyle) -> Result<Vec<u8>> {
        let effects = style.parsed_effects()?;
        let format = effects
            .iter()
            .rev()
            .find_map(|e| e.output_format.as_deref().and_then(Format::parse))
            .or_else(|| {
                image::guess_format(original_bytes)
                    .ok()
                    .and_then(|f| Format::of_mime(f.to_mime_type()))
            })
            .unwrap_or(Format::Jpeg);
        self.process(original_bytes, &effects, format)
    }

    /// Generate a derivative of `original_bytes`: `effects` applied to the
    /// upright picture, written as `format`.
    pub fn process(
        &self,
        original_bytes: &[u8],
        effects: &[ImageEffect],
        format: Format,
    ) -> Result<Vec<u8>> {
        // Guard against very large input files that could exhaust memory
        if original_bytes.len() > MAX_INPUT_SIZE {
            anyhow::bail!(
                "image too large: {} bytes exceeds {} byte limit",
                original_bytes.len(),
                MAX_INPUT_SIZE
            );
        }
        let mut img = load_upright(original_bytes)?;
        for effect in effects {
            img = apply_effect(img, effect);
        }
        encode(&img, format)
    }
}

/// Write `img` as `format`. JPEG has no alpha channel, so a picture with one
/// is flattened to RGB first; the others keep it.
fn encode(img: &DynamicImage, format: Format) -> Result<Vec<u8>> {
    let mut buf = Cursor::new(Vec::new());
    match format {
        Format::Jpeg => {
            let rgb = DynamicImage::ImageRgb8(img.to_rgb8());
            rgb.write_with_encoder(image::codecs::jpeg::JpegEncoder::new_with_quality(
                &mut buf,
                JPEG_QUALITY,
            ))
        }
        Format::Avif => {
            let pixels = if img.color().has_alpha() {
                DynamicImage::ImageRgba8(img.to_rgba8())
            } else {
                DynamicImage::ImageRgb8(img.to_rgb8())
            };
            pixels.write_with_encoder(image::codecs::avif::AvifEncoder::new_with_speed_quality(
                &mut buf,
                AVIF_SPEED,
                AVIF_QUALITY,
            ))
        }
        Format::Webp => {
            let pixels = if img.color().has_alpha() {
                DynamicImage::ImageRgba8(img.to_rgba8())
            } else {
                DynamicImage::ImageRgb8(img.to_rgb8())
            };
            pixels.write_to(&mut buf, image::ImageFormat::WebP)
        }
        Format::Png => img.write_to(&mut buf, image::ImageFormat::Png),
    }
    .context("failed to encode derivative")?;
    Ok(buf.into_inner())
}

/// The upright size of the image in `bytes`, read from its header (and its
/// EXIF orientation: a portrait phone photo stored sideways is reported
/// portrait, as its derivatives are drawn). `None` when it cannot be read.
pub fn upright_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    use image::ImageDecoder;
    let mut decoder = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?
        .into_decoder()
        .ok()?;
    let (w, h) = decoder.dimensions();
    let turned = matches!(
        decoder.orientation().ok(),
        Some(
            image::metadata::Orientation::Rotate90
                | image::metadata::Orientation::Rotate270
                | image::metadata::Orientation::Rotate90FlipH
                | image::metadata::Orientation::Rotate270FlipH
        )
    );
    Some(if turned { (h, w) } else { (w, h) })
}

/// Decode `bytes` and turn the picture upright by its EXIF orientation, so a
/// portrait phone photo is not served sideways. The effects see the upright
/// picture; the encoder writes no metadata, so the derivative carries no
/// orientation tag to apply twice, and none of the original's EXIF, XMP or
/// IPTC either.
fn load_upright(bytes: &[u8]) -> Result<DynamicImage> {
    use image::ImageDecoder;
    let mut decoder = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .context("failed to read image")?
        .into_decoder()
        .context("failed to load image")?;
    // `load_from_memory` applies the default limits, and reserves the decoded
    // buffer against them before decoding; `into_decoder` does neither.
    let mut limits = image::Limits::default();
    decoder
        .set_limits(limits.clone())
        .context("image too large")?;
    limits
        .reserve(decoder.total_bytes())
        .context("image too large")?;
    let orientation = decoder
        .orientation()
        .unwrap_or(image::metadata::Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(decoder).context("failed to load image")?;
    img.apply_orientation(orientation);
    Ok(img)
}

/// Clamp a dimension to MAX_DIMENSION.
fn clamp_dim(v: u32) -> u32 {
    v.min(MAX_DIMENSION)
}

/// Apply a single effect to an image.
fn apply_effect(img: DynamicImage, effect: &ImageEffect) -> DynamicImage {
    match effect.effect_type.as_str() {
        "scale" => {
            let w = clamp_dim(effect.width.unwrap_or(img.width()));
            let h = clamp_dim(effect.height.unwrap_or_else(|| {
                // Maintain aspect ratio
                let ratio = w as f64 / img.width().max(1) as f64;
                (img.height() as f64 * ratio) as u32
            }));
            img.resize(w, h.max(1), image::imageops::FilterType::Lanczos3)
        }
        "crop" => {
            let w = clamp_dim(effect.width.unwrap_or(img.width()));
            let h = clamp_dim(effect.height.unwrap_or(img.height()));
            img.resize_to_fill(w, h, image::imageops::FilterType::Lanczos3)
        }
        "resize" => {
            let w = clamp_dim(effect.width.unwrap_or(img.width()));
            let h = clamp_dim(effect.height.unwrap_or(img.height()));
            img.resize_exact(w, h, image::imageops::FilterType::Lanczos3)
        }
        "desaturate" => img.grayscale(),
        _ => {
            debug!(effect = %effect.effect_type, "unknown image effect, skipping");
            img
        }
    }
}

impl std::fmt::Debug for ImageStyleService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageStyleService").finish_non_exhaustive()
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn effect(kind: &str, width: Option<u32>, format: Option<&str>) -> ImageEffect {
        ImageEffect {
            effect_type: kind.to_string(),
            width,
            height: None,
            output_format: format.map(str::to_string),
        }
    }

    #[test]
    fn style_url_names_the_versioned_derivative_of_an_image() {
        let image = serde_json::json!({
            "url": "/files/2026/12/photo.jpg",
            "path": "2026/12/photo.jpg",
            "mime": "image/jpeg",
        });
        // A synthesised width resolves without the registry.
        let v = version(&[effect("scale", Some(400), None)]);
        assert_eq!(
            style_url_for_entry(&image, Some("w400")),
            format!("/files/styles/w400.{v}/2026/12/photo.jpg")
        );
        // A style nothing resolves keeps the unversioned address.
        assert_eq!(
            style_url_for_entry(&image, Some("b478h_unknown_style")),
            "/files/styles/b478h_unknown_style/2026/12/photo.jpg"
        );
        // No style, or an empty one, is the original.
        assert_eq!(
            style_url_for_entry(&image, None),
            "/files/2026/12/photo.jpg"
        );
        assert_eq!(
            style_url_for_entry(&image, Some(" ")),
            "/files/2026/12/photo.jpg"
        );
        // A name that cannot be a style is never put in a path.
        assert_eq!(
            style_url_for_entry(&image, Some("w400/../x")),
            "/files/2026/12/photo.jpg"
        );
    }

    #[test]
    fn style_url_keeps_the_original_of_anything_else() {
        let pdf = serde_json::json!({
            "url": "/files/2026/12/a.pdf",
            "path": "2026/12/a.pdf",
            "mime": "application/pdf",
        });
        assert_eq!(
            style_url_for_entry(&pdf, Some("thumbnail")),
            "/files/2026/12/a.pdf"
        );
        let no_path = serde_json::json!({"url": "https://cdn.example/a.jpg", "mime": "image/jpeg"});
        assert_eq!(
            style_url_for_entry(&no_path, Some("thumbnail")),
            "https://cdn.example/a.jpg"
        );
        assert_eq!(
            style_url_for_entry(&serde_json::json!({}), Some("thumbnail")),
            ""
        );
    }

    #[test]
    fn a_version_changes_with_every_effect_setting() {
        let a = version(&[effect("scale", Some(400), None)]);
        assert!(is_version(&a), "{a}");
        assert_eq!(a, version(&[effect("scale", Some(400), None)]), "stable");
        for other in [
            vec![effect("scale", Some(401), None)],
            vec![effect("crop", Some(400), None)],
            vec![effect("scale", Some(400), Some("webp"))],
            vec![
                effect("scale", Some(400), None),
                effect("desaturate", None, None),
            ],
        ] {
            assert_ne!(a, version(&other), "{other:?}");
        }
    }

    #[test]
    fn a_segment_is_a_name_and_an_optional_version() {
        assert_eq!(split_segment("thumbnail"), Some(("thumbnail", None)));
        assert_eq!(
            split_segment("card_400_avif.0a1b2c3d"),
            Some(("card_400_avif", Some("0a1b2c3d")))
        );
        for bad in [
            "",
            "thumbnail.",
            "thumbnail.XYZ",
            "thumbnail.0a1b2c3",
            "thumbnail.0A1B2C3D",
            "a.0a1b2c3d.0a1b2c3d",
            "w400/x.0a1b2c3d",
            ".0a1b2c3d",
        ] {
            assert_eq!(split_segment(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn synthesised_widths_resolve_with_and_without_a_format() {
        let plain = resolve("w800").unwrap();
        assert_eq!(plain.effects, vec![effect("scale", Some(800), None)]);
        let webp = resolve("w800_webp").unwrap();
        assert_eq!(webp.effects, vec![effect("scale", Some(800), Some("webp"))]);
        assert_ne!(plain.version, webp.version);
        // One spelling of each derivative: no leading zero, no `jpg` alias.
        for bad in [
            "w0",
            "w9999",
            "wabc",
            "w",
            "w+8",
            "w800_gif",
            "w800_",
            "w0800",
            "w800_jpg",
            "w800_JPEG",
        ] {
            assert!(resolve(bad).is_none(), "{bad}");
        }
        assert!(is_synthesised_name("w800"));
        assert!(is_synthesised_name("w800_avif"));
        assert!(is_synthesised_name("card_400_avif"));
        assert!(!is_synthesised_name("thumbnail"));
    }

    #[test]
    fn parse_effects_reads_a_chain() {
        let json = serde_json::json!([
            {"type": "scale", "width": 500},
            {"type": "crop", "width": 100, "height": 100}
        ]);
        let effects = parse_effects(&json).unwrap();
        assert_eq!(effects.len(), 2);
        assert_eq!(effects[0].effect_type, "scale");
        assert_eq!(effects[0].width, Some(500));
        assert_eq!(effects[1].effect_type, "crop");
        assert!(parse_effects(&serde_json::json!({"type": "scale"})).is_err());
    }

    #[test]
    fn dimension_clamped_to_max() {
        assert_eq!(clamp_dim(100), 100);
        assert_eq!(clamp_dim(4096), 4096);
        assert_eq!(clamp_dim(10000), MAX_DIMENSION);
        assert_eq!(clamp_dim(u32::MAX), MAX_DIMENSION);
    }

    #[test]
    fn max_input_size_constant() {
        assert_eq!(MAX_INPUT_SIZE, 50 * 1024 * 1024);
    }

    #[test]
    fn output_format_deserialization() {
        let effect: ImageEffect = serde_json::from_value(
            serde_json::json!({"type": "scale", "width": 800, "output_format": "avif"}),
        )
        .unwrap();
        assert_eq!(effect.output_format.as_deref(), Some("avif"));
        let effect: ImageEffect =
            serde_json::from_value(serde_json::json!({"type": "scale", "width": 800})).unwrap();
        assert!(effect.output_format.is_none());
    }

    /// **B478h, the PNG bug.** A style that names no format keeps the
    /// original's: a PNG's derivative is a PNG, not JPEG bytes served as
    /// `image/png`. JPEG is the default only for an original of no known
    /// format.
    #[test]
    fn a_style_naming_no_format_keeps_the_originals() {
        let plain = [effect("scale", Some(800), None)];
        assert_eq!(output_format(&plain, "a/photo.jpg"), Format::Jpeg);
        assert_eq!(output_format(&plain, "a/photo.JPEG"), Format::Jpeg);
        assert_eq!(output_format(&plain, "a/logo.png"), Format::Png);
        assert_eq!(output_format(&plain, "a/anim.gif"), Format::Png);
        assert_eq!(output_format(&plain, "a/pic.webp"), Format::Webp);
        assert_eq!(output_format(&plain, "a.dir/noext"), Format::Jpeg);
    }

    #[test]
    fn the_last_named_format_wins() {
        let effects = [
            effect("scale", Some(800), Some("png")),
            effect("crop", Some(400), Some("webp")),
        ];
        assert_eq!(output_format(&effects, "x.jpg"), Format::Webp);
        assert_eq!(
            output_format(&[effect("scale", None, Some("avif"))], "x.png"),
            Format::Avif
        );
        for f in Format::ALL {
            assert_eq!(Format::parse(f.token()), Some(f));
            assert!(f.mime().starts_with("image/"));
        }
    }

    /// Generate a minimal 2x2 PNG image for testing, with alpha when asked.
    fn test_png_bytes(alpha: bool) -> Vec<u8> {
        let img = if alpha {
            DynamicImage::ImageRgba8(image::RgbaImage::from_fn(2, 2, |_, _| {
                image::Rgba([128u8, 64, 32, 100])
            }))
        } else {
            DynamicImage::ImageRgb8(image::RgbImage::from_fn(2, 2, |_, _| {
                image::Rgb([128u8, 64, 32])
            }))
        };
        let mut buf = Cursor::new(Vec::new());
        img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
        buf.into_inner()
    }

    fn make(original: &[u8], format: Format) -> Vec<u8> {
        let mut img = image::load_from_memory(original).unwrap();
        img = apply_effect(img, &effect("scale", Some(2), None));
        encode(&img, format).unwrap()
    }

    #[test]
    fn every_format_writes_its_own_bytes_even_from_a_transparent_png() {
        for alpha in [false, true] {
            let png = test_png_bytes(alpha);
            let avif = make(&png, Format::Avif);
            assert_eq!(&avif[4..8], b"ftyp", "AVIF must start with ftyp box");
            let jpeg = make(&png, Format::Jpeg);
            assert_eq!(&jpeg[0..2], &[0xFF, 0xD8]);
            let webp = make(&png, Format::Webp);
            assert_eq!(&webp[0..4], b"RIFF");
            assert_eq!(&webp[8..12], b"WEBP");
            let out = make(&png, Format::Png);
            assert_eq!(&out[0..4], &[0x89, 0x50, 0x4E, 0x47]);
        }
    }

    #[test]
    fn upright_dimensions_reads_the_header() {
        let png = test_png_bytes(false);
        assert_eq!(upright_dimensions(&png), Some((2, 2)));
        assert_eq!(upright_dimensions(b"not an image"), None);
    }
}
