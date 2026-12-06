#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B380a: image metadata is removed from every stored image.
//!
//! The fixtures are built here, byte by byte: a JPEG, PNG, WebP and GIF each
//! carrying every kind of metadata the stripper must remove (EXIF with a GPS
//! IFD, XMP, IPTC, comments, text chunks, timestamps) and the two things it
//! must keep (the colour profile and the orientation). The pure tests call the
//! stripper; `uploads_follow_the_site_setting` goes through
//! `FileService::store` and `/files/`, changing the site setting as it goes, so
//! it is one test: the setting is shared by every test in the binary.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{defer_cleanup, run_test, shared_app};
use std::io::Cursor;
use trovato_kernel::file::metadata::{MetadataPolicy, has_stripper, strip};
use trovato_kernel::file::{ALLOWED_MIME_TYPES, FileService, UploadRejected};
use trovato_kernel::models::SiteConfig;
use trovato_kernel::services::image_style::{ImageStyle, ImageStyleService};
use uuid::Uuid;

const SERIAL: &str = "SN-0042-SECRET";
const MAKE: &str = "TestMakeCo";
const MODEL: &str = "TestModelX";
const COMMENT: &str = "comment-text-SECRET";
const ICC: &[u8] = b"ICC-PROFILE-BYTES-0123456789";
/// Latitude seconds as a rational numerator: a number found nowhere else.
const LAT_SECONDS: u32 = 123_457;
const LON_SECONDS: u32 = 765_431;

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn pixels() -> image::DynamicImage {
    let mut img = image::RgbImage::new(100, 50);
    for (x, y, p) in img.enumerate_pixels_mut() {
        *p = image::Rgb([(x * 2) as u8, (y * 5) as u8, ((x + y) * 3) as u8]);
    }
    image::DynamicImage::ImageRgb8(img)
}

fn encode(format: image::ImageFormat) -> Vec<u8> {
    let mut out = Cursor::new(Vec::new());
    pixels().write_to(&mut out, format).unwrap();
    out.into_inner()
}

fn rgba(bytes: &[u8]) -> Vec<u8> {
    image::load_from_memory(bytes)
        .unwrap()
        .to_rgba8()
        .into_raw()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// One IFD entry: tag, type, count, value bytes (little endian).
type Entry = (u16, u16, u32, Vec<u8>);

fn ifd(start: u32, entries: &[Entry]) -> Vec<u8> {
    let mut head = Vec::new();
    head.extend((entries.len() as u16).to_le_bytes());
    let mut extra = Vec::new();
    let extra_start = start + 2 + 12 * entries.len() as u32 + 4;
    for (tag, ty, count, value) in entries {
        head.extend(tag.to_le_bytes());
        head.extend(ty.to_le_bytes());
        head.extend(count.to_le_bytes());
        if value.len() <= 4 {
            let mut v = value.clone();
            v.resize(4, 0);
            head.extend(v);
        } else {
            head.extend((extra_start + extra.len() as u32).to_le_bytes());
            extra.extend(value);
            if extra.len() % 2 == 1 {
                extra.push(0);
            }
        }
    }
    head.extend(0u32.to_le_bytes());
    head.extend(extra);
    head
}

fn ascii(s: &str) -> Entry {
    let mut v = s.as_bytes().to_vec();
    v.push(0);
    (0, 2, v.len() as u32, v)
}

fn with_tag(tag: u16, e: Entry) -> Entry {
    (tag, e.1, e.2, e.3)
}

fn rationals(values: &[(u32, u32)]) -> Vec<u8> {
    values
        .iter()
        .flat_map(|(n, d)| n.to_le_bytes().into_iter().chain(d.to_le_bytes()))
        .collect()
}

/// A little endian TIFF block: IFD0 (Make, Model, Orientation, pointers to the
/// Exif and GPS IFDs), the Exif IFD (DateTimeOriginal, BodySerialNumber) and
/// the GPS IFD (latitude and longitude).
fn tiff(orientation: u16) -> Vec<u8> {
    let exif_entries = vec![
        with_tag(0x9003, ascii("2024:05:06 07:08:09")),
        with_tag(0xA431, ascii(SERIAL)),
    ];
    let gps_entries = vec![
        with_tag(1, ascii("N")),
        (
            2,
            5,
            3,
            rationals(&[(52, 1), (31, 1), (LAT_SECONDS, 10_000)]),
        ),
        with_tag(3, ascii("E")),
        (
            4,
            5,
            3,
            rationals(&[(13, 1), (24, 1), (LON_SECONDS, 10_000)]),
        ),
    ];
    let ifd0 = |exif_at: u32, gps_at: u32| -> Vec<Entry> {
        vec![
            with_tag(0x010F, ascii(MAKE)),
            with_tag(0x0110, ascii(MODEL)),
            (0x0112, 3, 1, orientation.to_le_bytes().to_vec()),
            (0x8769, 4, 1, exif_at.to_le_bytes().to_vec()),
            (0x8825, 4, 1, gps_at.to_le_bytes().to_vec()),
        ]
    };
    let ifd0_len = ifd(8, &ifd0(0, 0)).len() as u32;
    let exif_at = 8 + ifd0_len;
    let exif_len = ifd(exif_at, &exif_entries).len() as u32;
    let gps_at = exif_at + exif_len;
    let mut out = b"II*\0".to_vec();
    out.extend(8u32.to_le_bytes());
    out.extend(ifd(8, &ifd0(exif_at, gps_at)));
    out.extend(ifd(exif_at, &exif_entries));
    out.extend(ifd(gps_at, &gps_entries));
    out
}

const XMP: &str = "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF><rdf:Description exif:GPSLatitude=\"52,31.5N\" exif:GPSLongitude=\"13,24.5E\"/></rdf:RDF></x:xmpmeta>";

fn iptc() -> Vec<u8> {
    let mut sets = Vec::new();
    for (dataset, text) in [(90u8, "Berlin"), (101, "Germany"), (5, "TITLE-KEEPSAKE")] {
        sets.extend([0x1C, 2, dataset]);
        sets.extend((text.len() as u16).to_be_bytes());
        sets.extend(text.as_bytes());
    }
    let mut out = b"Photoshop 3.0\0".to_vec();
    out.extend(b"8BIM");
    out.extend(0x0404u16.to_be_bytes());
    out.extend([0, 0]);
    out.extend((sets.len() as u32).to_be_bytes());
    out.extend(sets);
    out
}

fn jpeg_segment(marker: u8, payload: &[u8]) -> Vec<u8> {
    let mut out = vec![0xFF, marker];
    out.extend((payload.len() as u16 + 2).to_be_bytes());
    out.extend(payload);
    out
}

/// A 100x50 JPEG carrying every kind of metadata.
fn jpeg_with_metadata(orientation: u16) -> Vec<u8> {
    let base = encode(image::ImageFormat::Jpeg);
    let mut exif = b"Exif\0\0".to_vec();
    exif.extend(tiff(orientation));
    let mut xmp = b"http://ns.adobe.com/xap/1.0/\0".to_vec();
    xmp.extend(XMP.as_bytes());
    let mut icc = b"ICC_PROFILE\0\x01\x01".to_vec();
    icc.extend(ICC);
    let mut out = base[..2].to_vec();
    out.extend(jpeg_segment(0xE1, &exif));
    out.extend(jpeg_segment(0xE1, &xmp));
    out.extend(jpeg_segment(0xED, &iptc()));
    out.extend(jpeg_segment(0xFE, COMMENT.as_bytes()));
    out.extend(jpeg_segment(0xE2, &icc));
    out.extend(&base[2..]);
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for byte in data {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 == 1 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = (data.len() as u32).to_be_bytes().to_vec();
    let mut body = kind.to_vec();
    body.extend(data);
    out.extend(&body);
    out.extend(crc32(&body).to_be_bytes());
    out
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for byte in data {
        a = (a + u32::from(*byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

/// A zlib stream holding `data` in one stored block.
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01, 0x01];
    out.extend((data.len() as u16).to_le_bytes());
    out.extend((!(data.len() as u16)).to_le_bytes());
    out.extend(data);
    out.extend(adler32(data).to_be_bytes());
    out
}

fn png_with_metadata() -> Vec<u8> {
    let base = encode(image::ImageFormat::Png);
    let ihdr_end = 8 + 12 + 13;
    let mut out = base[..ihdr_end].to_vec();
    let mut iccp = b"profile\0\0".to_vec();
    iccp.extend(zlib_stored(ICC));
    out.extend(png_chunk(b"iCCP", &iccp));
    out.extend(png_chunk(b"tEXt", format!("Comment\0{COMMENT}").as_bytes()));
    let mut itxt = b"Author\0\0\0en\0Autor\0".to_vec();
    itxt.extend(b"itxt-text-SECRET");
    out.extend(png_chunk(b"iTXt", &itxt));
    let mut ztxt = b"Software\0\0".to_vec();
    ztxt.extend(zlib_stored(b"ztxt-text-SECRET"));
    out.extend(png_chunk(b"zTXt", &ztxt));
    out.extend(png_chunk(b"eXIf", &tiff(1)));
    out.extend(png_chunk(b"tIME", &[0x07, 0xE8, 5, 6, 7, 8, 9]));
    out.extend(&base[ihdr_end..]);
    out
}

fn riff_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = kind.to_vec();
    out.extend((data.len() as u32).to_le_bytes());
    out.extend(data);
    if data.len() % 2 == 1 {
        out.push(0);
    }
    out
}

fn webp_with_metadata() -> Vec<u8> {
    let base = encode(image::ImageFormat::WebP);
    // `base` is RIFF, size, WEBP, then a bare VP8L chunk.
    let image_chunks = &base[12..];
    let mut vp8x = vec![0x20 | 0x08 | 0x04, 0, 0, 0];
    vp8x.extend(&99u32.to_le_bytes()[..3]);
    vp8x.extend(&49u32.to_le_bytes()[..3]);
    let mut body = b"WEBP".to_vec();
    body.extend(riff_chunk(b"VP8X", &vp8x));
    body.extend(riff_chunk(b"ICCP", ICC));
    body.extend(image_chunks);
    let mut exif = b"Exif\0\0".to_vec();
    exif.extend(tiff(1));
    body.extend(riff_chunk(b"EXIF", &exif));
    body.extend(riff_chunk(b"XMP ", XMP.as_bytes()));
    let mut out = b"RIFF".to_vec();
    out.extend((body.len() as u32).to_le_bytes());
    out.extend(body);
    out
}

fn gif_with_metadata() -> Vec<u8> {
    let base = encode(image::ImageFormat::Gif);
    let flags = base[10];
    let table = if flags & 0x80 != 0 {
        3usize << ((flags & 7) + 1)
    } else {
        0
    };
    let at = 13 + table;
    let mut out = base[..at].to_vec();
    out.extend([0x21, 0xFF, 0x0B]);
    out.extend(b"NETSCAPE2.0");
    out.extend([3, 1, 0, 0, 0]);
    out.extend([0x21, 0xFE, COMMENT.len() as u8]);
    out.extend(COMMENT.as_bytes());
    out.push(0);
    out.extend([0x21, 0xFF, 0x0B]);
    out.extend(b"XMP DataXMP");
    out.push(XMP.len() as u8);
    out.extend(XMP.as_bytes());
    out.push(0);
    out.extend(&base[at..]);
    out
}

fn fixture(mime: &str) -> Vec<u8> {
    match mime {
        "image/jpeg" => jpeg_with_metadata(6),
        "image/png" => png_with_metadata(),
        "image/webp" => webp_with_metadata(),
        "image/gif" => gif_with_metadata(),
        other => panic!("no fixture for {other}"),
    }
}

fn extension(mime: &str) -> &'static str {
    match mime {
        "image/jpeg" => "jpg",
        "image/png" => "png",
        "image/webp" => "webp",
        _ => "gif",
    }
}

const IMAGE_TYPES: [&str; 4] = ["image/jpeg", "image/png", "image/webp", "image/gif"];

// ---------------------------------------------------------------------------
// Reading metadata back
// ---------------------------------------------------------------------------

/// The TIFF block of the first APP1 Exif segment of a JPEG.
fn jpeg_tiff(jpeg: &[u8]) -> Option<Vec<u8>> {
    let mut at = 2;
    while at + 4 <= jpeg.len() && jpeg[at] == 0xFF {
        let marker = jpeg[at + 1];
        if marker == 0xDA {
            break;
        }
        let len = u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]) as usize;
        let payload = &jpeg[at + 4..at + 2 + len];
        if marker == 0xE1 && payload.starts_with(b"Exif\0\0") {
            return Some(payload[6..].to_vec());
        }
        at += 2 + len;
    }
    None
}

/// The tags of IFD0 of a TIFF block, either byte order, with their values.
fn ifd0_tags(tiff: &[u8]) -> Vec<(u16, u32)> {
    let be = &tiff[..2] == b"MM";
    let u16_at = |i: usize| {
        let b = [tiff[i], tiff[i + 1]];
        if be {
            u16::from_be_bytes(b)
        } else {
            u16::from_le_bytes(b)
        }
    };
    let u32_at = |i: usize| {
        let b = [tiff[i], tiff[i + 1], tiff[i + 2], tiff[i + 3]];
        if be {
            u32::from_be_bytes(b)
        } else {
            u32::from_le_bytes(b)
        }
    };
    let start = u32_at(4) as usize;
    (0..u16_at(start) as usize)
        .map(|i| {
            let e = start + 2 + 12 * i;
            let value = if u16_at(e + 2) == 3 {
                u32::from(u16_at(e + 8))
            } else {
                u32_at(e + 8)
            };
            (u16_at(e), value)
        })
        .collect()
}

fn orientation_of(jpeg: &[u8]) -> Option<u32> {
    let tiff = jpeg_tiff(jpeg)?;
    ifd0_tags(&tiff)
        .into_iter()
        .find(|(tag, _)| *tag == 0x0112)
        .map(|(_, v)| v)
}

/// Every marker that must be gone from a fully stripped image.
fn assert_fully_stripped(mime: &str, bytes: &[u8]) {
    let forbidden: &[&[u8]] = &[
        SERIAL.as_bytes(),
        MAKE.as_bytes(),
        MODEL.as_bytes(),
        COMMENT.as_bytes(),
        b"exif:GPS",
        b"x:xmpmeta",
        b"Berlin",
        b"TITLE-KEEPSAKE",
        b"itxt-text-SECRET",
        b"2024:05:06",
        &LAT_SECONDS.to_le_bytes(),
        &LON_SECONDS.to_le_bytes(),
        b"tEXt",
        b"iTXt",
        b"zTXt",
        b"eXIf",
        b"tIME",
        b"EXIF",
        b"XMP ",
        b"XMP Data",
        b"Photoshop",
        b"adobe:ns",
    ];
    for needle in forbidden {
        assert!(
            !contains(bytes, needle),
            "{mime}: {:?} survived stripping",
            String::from_utf8_lossy(needle)
        );
    }
}

fn assert_profile_kept(mime: &str, bytes: &[u8]) {
    match mime {
        "image/gif" => assert!(contains(bytes, b"NETSCAPE2.0"), "gif loop block kept"),
        "image/jpeg" => assert!(contains(bytes, ICC), "jpeg ICC kept"),
        "image/png" => assert!(contains(bytes, b"iCCP"), "png iCCP kept"),
        _ => assert!(
            contains(bytes, b"ICCP") && contains(bytes, ICC),
            "webp ICCP kept"
        ),
    }
}

// ---------------------------------------------------------------------------
// The stripper
// ---------------------------------------------------------------------------

#[test]
fn strip_removes_all_metadata_and_keeps_pixels_and_profile() {
    for mime in IMAGE_TYPES {
        let original = fixture(mime);
        assert!(contains(&original, COMMENT.as_bytes()) || mime == "image/webp");
        let stripped = strip(mime, &original, MetadataPolicy::Strip).expect(mime);
        assert_fully_stripped(mime, &stripped);
        assert_profile_kept(mime, &stripped);
        assert!(
            stripped.len() < original.len(),
            "{mime}: bytes were removed"
        );
        assert_eq!(
            rgba(&stripped),
            rgba(&original),
            "{mime}: same pixels after stripping"
        );
    }
}

#[test]
fn strip_keeps_the_orientation_of_a_jpeg_and_nothing_else_of_its_exif() {
    let stripped = strip("image/jpeg", &jpeg_with_metadata(6), MetadataPolicy::Strip).unwrap();
    assert_eq!(orientation_of(&stripped), Some(6));
    let tags = ifd0_tags(&jpeg_tiff(&stripped).unwrap());
    assert_eq!(
        tags,
        vec![(0x0112, 6)],
        "the minimal EXIF holds only Orientation"
    );
    // No orientation (or 1) means no EXIF at all.
    let plain = strip("image/jpeg", &jpeg_with_metadata(1), MetadataPolicy::Strip).unwrap();
    assert!(jpeg_tiff(&plain).is_none(), "orientation 1 writes no EXIF");
}

#[test]
fn strip_is_idempotent() {
    for mime in IMAGE_TYPES {
        let once = strip(mime, &fixture(mime), MetadataPolicy::Strip).unwrap();
        let twice = strip(mime, &once, MetadataPolicy::Strip).unwrap();
        assert_eq!(
            once, twice,
            "{mime}: stripping a stripped image changes nothing"
        );
    }
}

#[test]
fn png_chunks_keep_valid_crcs() {
    let stripped = strip("image/png", &png_with_metadata(), MetadataPolicy::Strip).unwrap();
    let mut at = 8;
    let mut kinds = Vec::new();
    while at < stripped.len() {
        let len = u32::from_be_bytes(stripped[at..at + 4].try_into().unwrap()) as usize;
        let body = &stripped[at + 4..at + 8 + len];
        let crc = u32::from_be_bytes(stripped[at + 8 + len..at + 12 + len].try_into().unwrap());
        assert_eq!(crc, crc32(body), "chunk CRC");
        kinds.push(String::from_utf8_lossy(&body[..4]).into_owned());
        at += 12 + len;
    }
    assert_eq!(kinds.first().map(String::as_str), Some("IHDR"));
    assert_eq!(kinds.last().map(String::as_str), Some("IEND"));
    assert!(kinds.iter().any(|k| k == "iCCP") && kinds.iter().any(|k| k == "IDAT"));
}

#[test]
fn webp_flags_and_riff_size_are_fixed() {
    let stripped = strip("image/webp", &webp_with_metadata(), MetadataPolicy::Strip).unwrap();
    let riff = u32::from_le_bytes(stripped[4..8].try_into().unwrap()) as usize;
    assert_eq!(riff + 8, stripped.len(), "RIFF size matches");
    assert_eq!(&stripped[12..16], b"VP8X");
    let flags = stripped[20];
    assert_eq!(flags & (0x08 | 0x04), 0, "EXIF and XMP bits are clear");
    assert_ne!(flags & 0x20, 0, "the ICC bit is kept");
}

#[test]
fn keep_without_location_removes_gps_iptc_location_and_xmp() {
    let original = jpeg_with_metadata(6);
    let kept = strip("image/jpeg", &original, MetadataPolicy::KeepWithoutLocation).unwrap();
    assert!(contains(&kept, MAKE.as_bytes()) && contains(&kept, MODEL.as_bytes()));
    assert!(contains(&kept, SERIAL.as_bytes()), "other EXIF is kept");
    assert!(contains(&kept, COMMENT.as_bytes()), "the comment is kept");
    assert!(!contains(&kept, &LAT_SECONDS.to_le_bytes()));
    assert!(!contains(&kept, &LON_SECONDS.to_le_bytes()));
    assert!(
        !contains(&kept, b"exif:GPS") && !contains(&kept, b"xmpmeta"),
        "XMP dropped"
    );
    assert!(
        !contains(&kept, b"Berlin") && !contains(&kept, b"Germany"),
        "IPTC location gone"
    );
    assert!(contains(&kept, b"TITLE-KEEPSAKE"), "other IPTC kept");
    let tags: Vec<u16> = ifd0_tags(&jpeg_tiff(&kept).unwrap())
        .into_iter()
        .map(|(t, _)| t)
        .collect();
    assert!(!tags.contains(&0x8825), "the GPS pointer is gone");
    assert!(tags.contains(&0x010F) && tags.contains(&0x0112));
    assert_eq!(rgba(&kept), rgba(&original));

    // PNG and WebP: the EXIF chunk loses its GPS, XMP goes.
    for mime in ["image/png", "image/webp"] {
        let kept = strip(mime, &fixture(mime), MetadataPolicy::KeepWithoutLocation).unwrap();
        assert!(contains(&kept, SERIAL.as_bytes()), "{mime}: EXIF kept");
        assert!(
            !contains(&kept, &LAT_SECONDS.to_le_bytes()),
            "{mime}: GPS removed"
        );
        assert!(!contains(&kept, b"exif:GPS"), "{mime}: XMP removed");
    }
}

#[test]
fn keep_everything_stores_the_original_bytes() {
    for mime in IMAGE_TYPES {
        let original = fixture(mime);
        assert_eq!(
            strip(mime, &original, MetadataPolicy::KeepAll).unwrap(),
            original
        );
    }
}

#[test]
fn a_malformed_image_is_refused_as_a_type_error() {
    let truncated_jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1, 0x7F, 0xFF, 1, 2, 3];
    let mut bad_png = png_with_metadata();
    bad_png.truncate(bad_png.len() - 20);
    let mut bad_webp = webp_with_metadata();
    bad_webp.truncate(bad_webp.len() - 5);
    let mut bad_gif = gif_with_metadata();
    bad_gif.truncate(bad_gif.len() - 8);
    for (mime, bytes) in [
        ("image/jpeg", truncated_jpeg),
        ("image/png", bad_png),
        ("image/webp", bad_webp),
        ("image/gif", bad_gif),
    ] {
        let err = strip(mime, &bytes, MetadataPolicy::Strip).expect_err(mime);
        assert!(
            matches!(
                err.downcast_ref::<UploadRejected>(),
                Some(UploadRejected::Type(_))
            ),
            "{mime}: {err:#}"
        );
    }
}

/// A JPEG with `extra` between its scan data and the end of image, as a
/// multi scan file carries metadata between scans.
fn jpeg_with_trailing_segments(extra: &[u8]) -> Vec<u8> {
    let mut base = encode(image::ImageFormat::Jpeg);
    let eoi = base.split_off(base.len() - 2);
    assert_eq!(eoi, [0xFF, 0xD9]);
    base.extend(extra);
    base.extend(eoi);
    base
}

#[test]
fn jpeg_metadata_after_the_first_scan_is_removed_too() {
    let mut exif = b"Exif\0\0".to_vec();
    exif.extend(tiff(1));
    let mut extra = jpeg_segment(0xE1, &exif);
    extra.extend(jpeg_segment(0xFE, COMMENT.as_bytes()));
    let original = jpeg_with_trailing_segments(&extra);
    for policy in [MetadataPolicy::Strip, MetadataPolicy::KeepWithoutLocation] {
        let out = strip("image/jpeg", &original, policy).unwrap();
        assert!(!contains(&out, &LAT_SECONDS.to_le_bytes()), "{policy:?}");
        assert_eq!(rgba(&out), rgba(&original), "{policy:?}: same pixels");
    }
    let stripped = strip("image/jpeg", &original, MetadataPolicy::Strip).unwrap();
    assert!(!contains(&stripped, COMMENT.as_bytes()));
    assert!(!contains(&stripped, MAKE.as_bytes()));
}

#[test]
fn keeping_metadata_without_location_removes_the_less_obvious_copies_of_it() {
    // A PNG XMP packet in an iTXt chunk, and a raw EXIF profile in a tEXt one.
    let base = png_with_metadata();
    let ihdr_end = 8 + 12 + 13;
    let mut xmp = b"XML:com.adobe.xmp\0\0\0\0\0".to_vec();
    xmp.extend(XMP.as_bytes());
    let mut png = base[..ihdr_end].to_vec();
    png.extend(png_chunk(b"iTXt", &xmp));
    png.extend(png_chunk(b"tEXt", b"Raw profile type exif\0RAWPROFILE-GPS"));
    png.extend(png_chunk(b"tEXt", b"Author\0plain-author-KEEPSAKE"));
    png.extend(&base[ihdr_end..]);
    let kept = strip("image/png", &png, MetadataPolicy::KeepWithoutLocation).unwrap();
    assert!(!contains(&kept, b"exif:GPS") && !contains(&kept, b"RAWPROFILE"));
    assert!(contains(&kept, b"plain-author-KEEPSAKE"), "other text kept");

    // An IPTC dataset after an extended length one, an extended length
    // location dataset, and the XMP and thumbnail resources of an APP13.
    let mut sets = vec![0x1C, 2, 5, 0x80, 0x01, 0x04];
    sets.extend(b"TITLE-KEEPSAKE".iter().take(4));
    sets.extend([0x1C, 2, 90, 0x80, 0x02, 0, 6]);
    sets.extend(b"Berlin");
    sets.extend([0x1C, 2, 101, 0, 7]);
    sets.extend(b"Germany");
    let mut app13 = b"Photoshop 3.0\0".to_vec();
    for (id, data) in [
        (0x0404u16, sets),
        (0x0424, XMP.as_bytes().to_vec()),
        (0x0409, b"THUMB-RESOURCE".to_vec()),
    ] {
        app13.extend(b"8BIM");
        app13.extend(id.to_be_bytes());
        app13.extend([0, 0]);
        app13.extend((data.len() as u32).to_be_bytes());
        app13.extend(&data);
        if data.len() % 2 == 1 {
            app13.push(0);
        }
    }
    let original = jpeg_with_trailing_segments(&jpeg_segment(0xED, &app13));
    let kept = strip("image/jpeg", &original, MetadataPolicy::KeepWithoutLocation).unwrap();
    for gone in ["Berlin", "Germany", "exif:GPS", "THUMB-RESOURCE"] {
        assert!(!contains(&kept, gone.as_bytes()), "{gone} survived");
    }
    assert!(contains(&kept, b"TITL"), "the other dataset is kept");
}

#[test]
fn a_thumbnail_loses_its_own_location_even_without_a_gps_pointer() {
    // IFD0 holds one entry (Make), IFD1 a thumbnail that carries a location.
    let mut tiff = b"II*\0\x08\0\0\0".to_vec();
    tiff.extend([1, 0]);
    tiff.extend([0x0F, 0x01, 2, 0, 4, 0, 0, 0]);
    tiff.extend(b"abc\0");
    tiff.extend(26u32.to_le_bytes()); // IFD1 at 26
    tiff.extend([2, 0]);
    tiff.extend([0x01, 0x02, 4, 0, 1, 0, 0, 0]);
    tiff.extend(56u32.to_le_bytes()); // thumbnail at 56
    tiff.extend([0x02, 0x02, 4, 0, 1, 0, 0, 0]);
    tiff.extend(16u32.to_le_bytes());
    tiff.extend(0u32.to_le_bytes());
    assert_eq!(tiff.len(), 56);
    tiff.extend(b"THUMB-GPS-SECRET");
    let mut payload = b"Exif\0\0".to_vec();
    payload.extend(tiff);
    let original = jpeg_with_trailing_segments(&jpeg_segment(0xE1, &payload));
    let kept = strip("image/jpeg", &original, MetadataPolicy::KeepWithoutLocation).unwrap();
    assert!(!contains(&kept, b"THUMB-GPS-SECRET"));
    assert!(contains(&kept, b"abc\0"), "the Make is kept");
}

#[test]
fn a_gif_comment_is_kept_when_metadata_is_kept_but_its_xmp_and_unknown_extensions_never() {
    let mut gif = gif_with_metadata();
    // An animation extension outside the allowlist goes with the others.
    let table = if gif[10] & 0x80 != 0 {
        3usize << ((gif[10] & 7) + 1)
    } else {
        0
    };
    let at = 13 + table;
    let mut extra = vec![0x21, 0xFF, 0x0B];
    extra.extend(b"ANIMEXTS1.0");
    extra.extend([3, 1, 0, 0, 0]);
    gif.splice(at..at, extra);
    let kept = strip("image/gif", &gif, MetadataPolicy::KeepWithoutLocation).unwrap();
    assert!(contains(&kept, COMMENT.as_bytes()), "comment kept");
    assert!(contains(&kept, b"NETSCAPE2.0"));
    assert!(!contains(&kept, b"XMP Data") && !contains(&kept, b"ANIMEXTS1.0"));
    let stripped = strip("image/gif", &gif, MetadataPolicy::Strip).unwrap();
    assert!(!contains(&stripped, COMMENT.as_bytes()));
    assert!(contains(&stripped, b"NETSCAPE2.0") && !contains(&stripped, b"ANIMEXTS1.0"));
}

#[test]
fn a_malformed_image_is_refused_under_every_policy() {
    let jpeg = vec![0xFF, 0xD8, 0xFF, 0xE1, 0x7F, 0xFF, 1, 2, 3];
    let png = png_with_metadata();
    // A PNG with a signature, an IHDR and an IEND but no image data.
    let mut no_data = png[..8 + 12 + 13].to_vec();
    no_data.extend(png_chunk(b"IEND", b""));
    for policy in [
        MetadataPolicy::Strip,
        MetadataPolicy::KeepWithoutLocation,
        MetadataPolicy::KeepAll,
    ] {
        for (mime, bytes) in [("image/jpeg", &jpeg), ("image/png", &no_data)] {
            let err = strip(mime, bytes, policy).expect_err(mime);
            assert!(
                matches!(
                    err.downcast_ref::<UploadRejected>(),
                    Some(UploadRejected::Type(_))
                ),
                "{mime} {policy:?}: {err:#}"
            );
        }
    }
}

#[test]
fn every_allowed_image_type_has_a_stripper() {
    for mime in ALLOWED_MIME_TYPES
        .iter()
        .filter(|m| m.starts_with("image/"))
    {
        assert!(
            has_stripper(mime),
            "{mime} is allowed for upload but has no metadata stripper: write one in file/metadata.rs"
        );
    }
}

// ---------------------------------------------------------------------------
// Derivatives
// ---------------------------------------------------------------------------

fn width_style() -> ImageStyle {
    ImageStyle {
        id: Uuid::now_v7(),
        name: "b380a_width".to_string(),
        label: "Width 50".to_string(),
        effects: serde_json::json!([{ "type": "scale", "width": 50 }]),
        created: 0,
        changed: 0,
    }
}

#[test]
fn a_derivative_is_upright_and_carries_no_metadata() {
    run_test(async {
        let app = shared_app().await;
        let service = ImageStyleService::new(app.db.clone());
        let raw = jpeg_with_metadata(6);
        let stripped = strip("image/jpeg", &raw, MetadataPolicy::Strip).unwrap();
        for original in [raw, stripped] {
            let derivative = service.process_image(&original, &width_style()).unwrap();
            let img = image::load_from_memory(&derivative).unwrap();
            assert_eq!(
                (img.width(), img.height()),
                (50, 100),
                "orientation 6 turns a 100x50 original into a portrait"
            );
            assert_fully_stripped("derivative", &derivative);
            assert!(jpeg_tiff(&derivative).is_none(), "no EXIF at all");
        }
        // An upright original is unchanged by the orientation step.
        let upright = jpeg_with_metadata(1);
        let derivative = service.process_image(&upright, &width_style()).unwrap();
        let img = image::load_from_memory(&derivative).unwrap();
        assert_eq!((img.width(), img.height()), (50, 25));
    });
}

// ---------------------------------------------------------------------------
// Through FileService::store and /files/
// ---------------------------------------------------------------------------

async fn stored_bytes(app: &common::TestApp, cookies: &str, uri: &str) -> Vec<u8> {
    let path = uri.strip_prefix("local://").unwrap();
    let resp = app
        .request_with_cookies(
            Request::get(format!("/files/{path}"))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    assert_eq!(resp.status(), StatusCode::OK, "GET /files/{path}");
    to_bytes(resp.into_body(), usize::MAX)
        .await
        .unwrap()
        .to_vec()
}

async fn upload_fixture(
    app: &common::TestApp,
    owner: Uuid,
    mime: &str,
    data: &[u8],
) -> trovato_kernel::file::UploadResult {
    let name = format!("b380a-{}.{}", Uuid::now_v7().simple(), extension(mime));
    let up = app
        .state
        .files()
        .upload(owner, &name, mime, data)
        .await
        .expect(mime);
    let files = app.state.files().clone();
    let id = up.id;
    defer_cleanup(move || async move {
        files.delete(id).await.ok();
    });
    up
}

async fn filesize_of(app: &common::TestApp, id: Uuid) -> i64 {
    sqlx::query_scalar("SELECT filesize FROM file_managed WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// Held for the whole of a test that changes, or depends on, the site's image
/// metadata settings: they are shared by every test of the binary, under
/// libtest as well as under nextest (which also groups them).
fn policy_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[test]
fn uploads_follow_the_site_setting() {
    let _policy = policy_lock();
    run_test(async {
        let app = shared_app().await;
        let name = common::username("b380a");
        let cookies = app
            .create_and_login_admin(&name, "password123", &format!("{name}@example.test"))
            .await;
        let owner = common::user_id_of(app, &name).await;
        for key in ["file_metadata_policy", "file_metadata_keep_location"] {
            let previous = SiteConfig::get(&app.db, key).await.unwrap();
            let db = app.db.clone();
            defer_cleanup(move || async move {
                match previous {
                    Some(v) => SiteConfig::set(&db, key, v).await.unwrap(),
                    None => {
                        SiteConfig::delete(&db, key).await.unwrap();
                    }
                }
            });
            SiteConfig::delete(&app.db, key).await.unwrap();
        }

        // Default, setting absent: strip everything, location included.
        for mime in IMAGE_TYPES {
            let original = fixture(mime);
            let up = upload_fixture(app, owner, mime, &original).await;
            let served = stored_bytes(app, &cookies, &up.uri).await;
            assert_fully_stripped(mime, &served);
            assert_profile_kept(mime, &served);
            assert_eq!(
                served,
                strip(mime, &original, MetadataPolicy::Strip).unwrap()
            );
            assert_eq!(rgba(&served), rgba(&original), "{mime}: pixels");
            assert_eq!(
                filesize_of(app, up.id).await,
                served.len() as i64,
                "{mime}: filesize"
            );
            assert_eq!(up.size, served.len() as i64, "{mime}: reported size");
            if mime == "image/jpeg" {
                assert_eq!(orientation_of(&served), Some(6));
            }
        }

        // uploader_choice behaves as strip until the per upload choice exists.
        SiteConfig::set(
            &app.db,
            "file_metadata_policy",
            serde_json::json!("uploader_choice"),
        )
        .await
        .unwrap();
        let up = upload_fixture(app, owner, "image/jpeg", &jpeg_with_metadata(6)).await;
        assert_fully_stripped("image/jpeg", &stored_bytes(app, &cookies, &up.uri).await);

        // Keep, no location.
        SiteConfig::set(&app.db, "file_metadata_policy", serde_json::json!("keep"))
            .await
            .unwrap();
        let original = jpeg_with_metadata(6);
        let up = upload_fixture(app, owner, "image/jpeg", &original).await;
        let served = stored_bytes(app, &cookies, &up.uri).await;
        assert!(contains(&served, MAKE.as_bytes()) && contains(&served, MODEL.as_bytes()));
        assert!(!contains(&served, &LAT_SECONDS.to_le_bytes()), "GPS gone");
        assert!(!contains(&served, b"exif:GPS"), "XMP gone");
        assert_eq!(filesize_of(app, up.id).await, served.len() as i64);

        // Keep, with location: the bytes as uploaded.
        SiteConfig::set(
            &app.db,
            "file_metadata_keep_location",
            serde_json::json!(true),
        )
        .await
        .unwrap();
        let up = upload_fixture(app, owner, "image/jpeg", &original).await;
        assert_eq!(stored_bytes(app, &cookies, &up.uri).await, original);
        assert_eq!(filesize_of(app, up.id).await, original.len() as i64);
    });
}

#[test]
fn storing_the_same_id_twice_writes_nothing_the_second_time() {
    let _policy = policy_lock();
    run_test(async {
        use trovato_kernel::file::{FileStatus, MetadataChoice, StoreFile};
        let app = shared_app().await;
        let name = common::username("b380a_idem");
        app.create_test_user(&name, "password123", &format!("{name}@example.test"))
            .await;
        let owner = common::user_id_of(app, &name).await;
        let id = Uuid::now_v7();
        let files = app.state.files().clone();
        defer_cleanup(move || async move {
            files.delete(id).await.ok();
        });
        let data = jpeg_with_metadata(6);
        let filename = format!("b380a-{}.jpg", id.simple());
        let store = || {
            app.state.files().store(StoreFile {
                id,
                owner_id: owner,
                filename: &filename,
                mime_type: "image/jpeg",
                data: &data,
                status: FileStatus::Permanent,
                alt_text: None,
                tenant_id: None,
                metadata: MetadataChoice::SiteDefault,
            })
        };
        let first = store().await.unwrap();
        let changed = |app: &common::TestApp| {
            let pool = app.db.clone();
            async move {
                sqlx::query_scalar::<_, i64>("SELECT changed FROM file_managed WHERE id = $1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };
        let before = changed(app).await;
        tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
        let second = store().await.unwrap();
        assert_eq!(first.uri, second.uri);
        assert_eq!(before, changed(app).await, "the row was not touched");
    });
}

#[test]
fn heic_and_malformed_uploads_are_refused() {
    let _policy = policy_lock();
    run_test(async {
        let app = shared_app().await;
        let owner = Uuid::nil();
        let mut heic = vec![0, 0, 0, 0x18];
        heic.extend(b"ftypheic");
        heic.extend([0; 16]);
        let err = app
            .state
            .files()
            .upload(owner, "photo.heic", "image/heic", &heic)
            .await
            .expect_err("heic");
        assert!(matches!(
            err.downcast_ref::<UploadRejected>(),
            Some(UploadRejected::Type(_))
        ));

        let mut bad = jpeg_with_metadata(6);
        bad.truncate(40);
        let err = FileService::validate_file("x.jpg", "image/jpeg", &bad);
        assert!(err.is_ok(), "validate_file only checks magic bytes");
        let err = app
            .state
            .files()
            .upload(owner, "x.jpg", "image/jpeg", &bad)
            .await
            .expect_err("a malformed jpeg is never stored unstripped");
        assert!(matches!(
            err.downcast_ref::<UploadRejected>(),
            Some(UploadRejected::Type(_))
        ));
    });
}
