#![doc = include_str!("../README.md")]

use std::io::Cursor;

use anyhow::{Context, Result};
use image::{DynamicImage, ImageDecoder, imageops::FilterType};

/// How a derivative is written.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    /// JPEG at `quality` (1 to 100); a picture with alpha is flattened.
    Jpeg {
        /// The encoder quality.
        quality: u8,
    },
    /// AVIF at `speed` (1 slowest, 10 fastest) and `quality` (1 to 100).
    Avif {
        /// The encoder speed.
        speed: u8,
        /// The encoder quality.
        quality: u8,
    },
    /// Lossless WebP.
    Webp,
    /// PNG.
    Png,
}

/// Decode `bytes` and turn the picture upright by its EXIF orientation,
/// within the `image` crate's default limits, reserved before decoding.
///
/// # Errors
///
/// When the bytes are not an image the decoder reads, or too large.
pub fn load_upright(bytes: &[u8]) -> Result<DynamicImage> {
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

/// The upright size of the image in `bytes`, read from its header and its
/// EXIF orientation. `None` when it cannot be read.
pub fn upright_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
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

/// `img` scaled to fit inside `width` by `height`, keeping its shape.
pub fn scale(img: &DynamicImage, width: u32, height: u32) -> DynamicImage {
    img.resize(width, height, FilterType::Lanczos3)
}

/// `img` scaled to cover `width` by `height` and cut to it around the centre.
pub fn fill(img: &DynamicImage, width: u32, height: u32) -> DynamicImage {
    img.resize_to_fill(width, height, FilterType::Lanczos3)
}

/// `img` stretched to exactly `width` by `height`.
pub fn stretch(img: &DynamicImage, width: u32, height: u32) -> DynamicImage {
    img.resize_exact(width, height, FilterType::Lanczos3)
}

/// `img` in grey.
pub fn desaturate(img: &DynamicImage) -> DynamicImage {
    img.grayscale()
}

/// Write `img` as `encoding`. JPEG has no alpha channel, so a picture with
/// one is flattened to RGB first; the others keep it.
///
/// # Errors
///
/// When the encoder fails.
pub fn encode(img: &DynamicImage, encoding: Encoding) -> Result<Vec<u8>> {
    let mut buf = Cursor::new(Vec::new());
    let rgb_or_rgba = || {
        if img.color().has_alpha() {
            DynamicImage::ImageRgba8(img.to_rgba8())
        } else {
            DynamicImage::ImageRgb8(img.to_rgb8())
        }
    };
    match encoding {
        Encoding::Jpeg { quality } => DynamicImage::ImageRgb8(img.to_rgb8()).write_with_encoder(
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut buf, quality),
        ),
        Encoding::Avif { speed, quality } => rgb_or_rgba().write_with_encoder(
            image::codecs::avif::AvifEncoder::new_with_speed_quality(&mut buf, speed, quality),
        ),
        Encoding::Webp => rgb_or_rgba().write_to(&mut buf, image::ImageFormat::WebP),
        Encoding::Png => img.write_to(&mut buf, image::ImageFormat::Png),
    }
    .context("failed to encode derivative")?;
    Ok(buf.into_inner())
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn each_encoding_round_trips_its_size() {
        let img = DynamicImage::ImageRgb8(image::RgbImage::from_fn(40, 20, |x, y| {
            image::Rgb([(x * 6) as u8, (y * 12) as u8, 90])
        }));
        for (encoding, format) in [
            (Encoding::Jpeg { quality: 82 }, image::ImageFormat::Jpeg),
            (
                Encoding::Avif {
                    speed: 8,
                    quality: 70,
                },
                image::ImageFormat::Avif,
            ),
            (Encoding::Webp, image::ImageFormat::WebP),
            (Encoding::Png, image::ImageFormat::Png),
        ] {
            let bytes = encode(&scale(&img, 10, 4096), encoding).unwrap();
            assert_eq!(image::guess_format(&bytes).unwrap(), format, "{encoding:?}");
            // The `image` crate writes AVIF but does not read it.
            if format != image::ImageFormat::Avif {
                assert_eq!(upright_dimensions(&bytes), Some((10, 5)), "{encoding:?}");
            }
        }
        assert_eq!(fill(&img, 8, 8).width(), 8);
        assert_eq!(stretch(&img, 7, 3).height(), 3);
        assert_eq!(desaturate(&img).width(), 40);
    }
}
