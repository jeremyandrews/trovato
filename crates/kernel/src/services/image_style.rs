//! Image style service for on-demand derivative generation.
//!
//! Loads style configuration from DB, applies effect chains
//! (scale, crop, resize, desaturate). The route stores each derivative through
//! the file store, at `derivative_uri`.

use std::io::Cursor;
use std::sync::Arc;

use anyhow::{Context, Result};
use image::DynamicImage;
use sqlx::PgPool;
use tokio::sync::Semaphore;
use tracing::debug;
use uuid::Uuid;

/// Maximum allowed dimension (width or height) for image effects.
/// Prevents CPU-DoS from styles requesting e.g. 100000x100000 output.
const MAX_DIMENSION: u32 = 4096;

/// Maximum input file size for image processing (50 MB).
const MAX_INPUT_SIZE: usize = 50 * 1024 * 1024;

/// Maximum concurrent image processing operations.
/// Prevents CPU exhaustion from many simultaneous derivative requests.
const MAX_CONCURRENT_PROCESSING: usize = 4;

/// Image style definition.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, sqlx::FromRow)]
pub struct ImageStyle {
    pub id: Uuid,
    pub name: String,
    pub label: String,
    pub effects: serde_json::Value,
    pub created: i64,
    pub changed: i64,
}

/// A single image effect in a style's effect chain.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ImageEffect {
    #[serde(rename = "type")]
    pub effect_type: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Output format override. If `None`, defaults to JPEG.
    /// Supported values: `"jpeg"`, `"png"`, `"webp"`, `"avif"`.
    #[serde(default)]
    pub output_format: Option<String>,
}

/// The file store URI of `original_path`'s derivative in `style_name`:
/// `local://styles/<style>/<path>`, beside the originals, so with an S3 store
/// every server shares one copy, and with a directory it is the same file the
/// disk cache always used (`UPLOADS_DIR/styles/...`). The `/files/` route never
/// serves this tree (`is_original_upload_path`); derivatives are served only by
/// the image style route, which checks access against the original.
pub fn derivative_uri(style_name: &str, original_path: &str) -> String {
    format!("local://styles/{style_name}/{original_path}")
}

/// The address `/files/styles/<style>/<path>` serves `original_path` at in
/// `style_name`, or `None` when `style_name` cannot be a style's machine name
/// or `original_path` is empty. The route checks access against the original
/// on every request, so the address shows nothing its original would not.
pub fn derivative_url(style_name: &str, original_path: &str) -> Option<String> {
    (crate::routes::image_style::is_style_name(style_name) && !original_path.is_empty())
        .then(|| format!("/files/styles/{style_name}/{original_path}"))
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

    /// Acquire a processing permit. Returns an error if the semaphore is closed.
    ///
    /// Callers should hold the permit for the duration of image processing.
    pub async fn acquire_processing_permit(&self) -> Result<tokio::sync::SemaphorePermit<'_>> {
        self.processing_semaphore
            .acquire()
            .await
            .map_err(|_| anyhow::anyhow!("image processing semaphore closed"))
    }

    /// Load a style by name.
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

    /// Generate a derivative image by applying the style's effect chain.
    pub fn process_image(&self, original_bytes: &[u8], style: &ImageStyle) -> Result<Vec<u8>> {
        // Guard against very large input files that could exhaust memory
        if original_bytes.len() > MAX_INPUT_SIZE {
            anyhow::bail!(
                "image too large: {} bytes exceeds {} byte limit",
                original_bytes.len(),
                MAX_INPUT_SIZE
            );
        }

        let effects: Vec<ImageEffect> = serde_json::from_value(style.effects.clone())
            .context("failed to parse image effects")?;

        let mut img = load_upright(original_bytes)?;

        for effect in &effects {
            img = apply_effect(img, effect);
        }

        // Determine output format from the last effect that specifies one,
        // or fall back to JPEG (reasonable default for derivatives).
        let image_format = resolve_output_format(&effects);

        let mut buf = Cursor::new(Vec::new());
        img.write_to(&mut buf, image_format)
            .context("failed to encode derivative")?;

        Ok(buf.into_inner())
    }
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
            img.resize(w, h, image::imageops::FilterType::Lanczos3)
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

/// Determine the output image format from an effect chain.
///
/// Scans effects in reverse order for the first `output_format` override.
/// Defaults to JPEG if no effect specifies a format.
fn resolve_output_format(effects: &[ImageEffect]) -> image::ImageFormat {
    let format = effects
        .iter()
        .rev()
        .find_map(|e| e.output_format.as_deref())
        .unwrap_or("jpeg");

    match format {
        "avif" => image::ImageFormat::Avif,
        "webp" => image::ImageFormat::WebP,
        "png" => image::ImageFormat::Png,
        _ => image::ImageFormat::Jpeg,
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

    #[test]
    fn style_url_names_the_derivative_of_an_image() {
        let image = serde_json::json!({
            "url": "/files/2026/12/photo.jpg",
            "path": "2026/12/photo.jpg",
            "mime": "image/jpeg",
        });
        assert_eq!(
            style_url_for_entry(&image, Some("thumbnail")),
            "/files/styles/thumbnail/2026/12/photo.jpg"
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
    fn parse_effects() {
        let json = serde_json::json!([
            {"type": "scale", "width": 500},
            {"type": "crop", "width": 100, "height": 100}
        ]);
        let effects: Vec<ImageEffect> = serde_json::from_value(json).unwrap();
        assert_eq!(effects.len(), 2);
        assert_eq!(effects[0].effect_type, "scale");
        assert_eq!(effects[0].width, Some(500));
        assert_eq!(effects[1].effect_type, "crop");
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
    fn output_format_deserialization_with_format() {
        let json = serde_json::json!(
            {"type": "scale", "width": 800, "output_format": "avif"}
        );
        let effect: ImageEffect = serde_json::from_value(json).unwrap();
        assert_eq!(effect.output_format.as_deref(), Some("avif"));
    }

    #[test]
    fn output_format_deserialization_without_format() {
        let json = serde_json::json!(
            {"type": "scale", "width": 800}
        );
        let effect: ImageEffect = serde_json::from_value(json).unwrap();
        assert!(effect.output_format.is_none());
    }

    #[test]
    fn resolve_output_format_defaults_to_jpeg() {
        let effects = vec![ImageEffect {
            effect_type: "scale".to_string(),
            width: Some(800),
            height: None,
            output_format: None,
        }];
        assert_eq!(resolve_output_format(&effects), image::ImageFormat::Jpeg);
    }

    #[test]
    fn resolve_output_format_picks_avif() {
        let effects = vec![ImageEffect {
            effect_type: "scale".to_string(),
            width: Some(800),
            height: None,
            output_format: Some("avif".to_string()),
        }];
        assert_eq!(resolve_output_format(&effects), image::ImageFormat::Avif);
    }

    #[test]
    fn resolve_output_format_picks_webp() {
        let effects = vec![ImageEffect {
            effect_type: "scale".to_string(),
            width: Some(800),
            height: None,
            output_format: Some("webp".to_string()),
        }];
        assert_eq!(resolve_output_format(&effects), image::ImageFormat::WebP);
    }

    #[test]
    fn resolve_output_format_uses_last_specified() {
        let effects = vec![
            ImageEffect {
                effect_type: "scale".to_string(),
                width: Some(800),
                height: None,
                output_format: Some("png".to_string()),
            },
            ImageEffect {
                effect_type: "crop".to_string(),
                width: Some(400),
                height: Some(400),
                output_format: Some("webp".to_string()),
            },
        ];
        assert_eq!(resolve_output_format(&effects), image::ImageFormat::WebP);
    }

    /// Generate a minimal 2x2 PNG image for testing.
    fn test_png_bytes() -> Vec<u8> {
        let img = image::RgbImage::from_fn(2, 2, |_, _| image::Rgb([128u8, 64, 32]));
        let mut buf = Cursor::new(Vec::new());
        DynamicImage::ImageRgb8(img)
            .write_to(&mut buf, image::ImageFormat::Png)
            .unwrap();
        buf.into_inner()
    }

    /// Apply an effect chain and encode to the resolved format (no DB/service needed).
    fn encode_test_image(original: &[u8], effects_json: serde_json::Value) -> Vec<u8> {
        let effects: Vec<ImageEffect> = serde_json::from_value(effects_json).unwrap();
        let mut img = image::load_from_memory(original).unwrap();
        for effect in &effects {
            img = apply_effect(img, effect);
        }
        let image_format = resolve_output_format(&effects);
        let mut buf = Cursor::new(Vec::new());
        img.write_to(&mut buf, image_format).unwrap();
        buf.into_inner()
    }

    #[test]
    fn process_image_avif_output() {
        let result = encode_test_image(
            &test_png_bytes(),
            serde_json::json!([{"type": "scale", "width": 2, "output_format": "avif"}]),
        );
        // AVIF is an ISOBMFF container: starts with an ftyp box.
        // Bytes 4..8 = "ftyp", bytes 8..12 = brand (usually "avif" or "avis")
        assert_eq!(&result[4..8], b"ftyp", "AVIF must start with ftyp box");
    }

    #[test]
    fn process_image_default_jpeg_output() {
        let result = encode_test_image(
            &test_png_bytes(),
            serde_json::json!([{"type": "scale", "width": 2}]),
        );
        // JPEG magic bytes: FF D8
        assert_eq!(result[0], 0xFF);
        assert_eq!(result[1], 0xD8);
    }

    #[test]
    fn process_image_webp_output() {
        let result = encode_test_image(
            &test_png_bytes(),
            serde_json::json!([{"type": "scale", "width": 2, "output_format": "webp"}]),
        );
        // WebP magic bytes: RIFF....WEBP
        assert_eq!(&result[0..4], b"RIFF");
        assert_eq!(&result[8..12], b"WEBP");
    }

    #[test]
    fn process_image_png_output() {
        let result = encode_test_image(
            &test_png_bytes(),
            serde_json::json!([{"type": "scale", "width": 2, "output_format": "png"}]),
        );
        // PNG magic bytes: 89 50 4E 47
        assert_eq!(&result[0..4], &[0x89, 0x50, 0x4E, 0x47]);
    }
}
