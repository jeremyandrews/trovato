#![allow(clippy::unwrap_used, clippy::expect_used)] // tests assert by panicking
//! PDF conversion: fixtures built in code with the `lopdf` writer, golden
//! Markdown, limits and malformed input.

use std::path::PathBuf;

use lopdf::content::{Content, Operation};
use lopdf::{Document, Object, Stream, StringFormat, dictionary};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use trovato_doc_convert::{ConvertError, DocKind, Limits, convert, detect};

fn golden(name: &str, actual: &str) {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests/golden")
        .join(name);
    if std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1") {
        std::fs::write(&path, actual).expect("write golden");
        return;
    }
    let want = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e} (run with UPDATE_GOLDEN=1)", path.display()));
    assert_eq!(actual, want, "golden mismatch for {name}");
}

/// One text line of a page: a `Tj` of WinAnsi text at a position.
fn text(ops: &mut Vec<Operation>, x: f32, y: f32, size: f32, s: &str) {
    ops.push(Operation::new("BT", vec![]));
    ops.push(Operation::new("Tf", vec!["F1".into(), size.into()]));
    ops.push(Operation::new("Td", vec![x.into(), y.into()]));
    // The bullet is 0x95 in WinAnsi.
    let bytes: Vec<u8> = s
        .chars()
        .map(|c| if c == '•' { 0x95 } else { c as u8 })
        .collect();
    ops.push(Operation::new(
        "Tj",
        vec![Object::String(bytes, StringFormat::Literal)],
    ));
    ops.push(Operation::new("ET", vec![]));
}

/// An uncompressed 2 by 2 RGB image.
fn rgb_image() -> Stream {
    Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => 2, "Height" => 2,
            "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
        },
        vec![255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255],
    )
}

fn place_image(ops: &mut Vec<Operation>, x: f32, y: f32, size: f32) {
    ops.push(Operation::new("q", vec![]));
    ops.push(Operation::new(
        "cm",
        vec![
            size.into(),
            0.into(),
            0.into(),
            size.into(),
            x.into(),
            y.into(),
        ],
    ));
    ops.push(Operation::new("Do", vec!["Im1".into()]));
    ops.push(Operation::new("Q", vec![]));
}

/// A document from per page content, each page optionally with an image.
fn build(pages: Vec<(Vec<Operation>, Option<Stream>)>) -> Document {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(dictionary! {
        "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica",
        "Encoding" => "WinAnsiEncoding",
    });
    let mut kids: Vec<Object> = Vec::new();
    for (ops, image) in pages {
        let mut res = dictionary! { "Font" => dictionary! { "F1" => font } };
        if let Some(img) = image {
            let id = doc.add_object(img);
            res.set("XObject", dictionary! { "Im1" => id });
        }
        let content = doc.add_object(Stream::new(
            dictionary! {},
            Content { operations: ops }.encode().expect("encode"),
        ));
        let page = doc.add_object(dictionary! {
            "Type" => "Page", "Parent" => pages_id, "Contents" => content,
            "Resources" => res,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        });
        kids.push(page.into());
    }
    let count = kids.len() as i64;
    doc.objects.insert(
        pages_id,
        dictionary! { "Type" => "Pages", "Kids" => kids, "Count" => count }.into(),
    );
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);
    doc
}

fn bytes(mut doc: Document) -> Vec<u8> {
    let mut out = Vec::new();
    doc.save_to(&mut out).expect("save");
    out
}

fn one_column() -> Vec<u8> {
    let mut o = Vec::new();
    text(&mut o, 72.0, 740.0, 24.0, "Annual Report");
    text(&mut o, 72.0, 700.0, 16.0, "Overview");
    text(
        &mut o,
        72.0,
        670.0,
        11.0,
        "The quick brown fox jumps over the lazy dog and keeps run-",
    );
    text(
        &mut o,
        72.0,
        656.0,
        11.0,
        "ning through the quiet field until the evening comes down.",
    );
    text(&mut o, 72.0, 620.0, 11.0, "• First point of the list");
    text(&mut o, 72.0, 606.0, 11.0, "• Second point of the list");
    text(&mut o, 90.0, 592.0, 11.0, "• A nested point below it");
    text(&mut o, 72.0, 578.0, 11.0, "• Third point of the list");
    text(
        &mut o,
        72.0,
        540.0,
        11.0,
        "A closing paragraph sits here after the list, long enough to count.",
    );
    bytes(build(vec![(o, None)]))
}

fn two_column() -> Vec<u8> {
    let mut o = Vec::new();
    text(&mut o, 72.0, 750.0, 20.0, "Two Columns");
    let left = [
        "Left column line one is here",
        "Left column line two follows",
        "Left column line three stays",
        "Left column line four ends it",
    ];
    let right = [
        "Right column line one is here",
        "Right column line two follows",
        "Right column line three stays",
        "Right column line four ends it",
    ];
    for (i, (l, r)) in left.iter().zip(right).enumerate() {
        let y = 700.0 - 14.0 * i as f32;
        text(&mut o, 72.0, y, 11.0, l);
        text(&mut o, 330.0, y, 11.0, r);
    }
    bytes(build(vec![(o, None)]))
}

fn table() -> Vec<u8> {
    let mut o = Vec::new();
    text(
        &mut o,
        72.0,
        740.0,
        11.0,
        "The figures for the quarter are in the table below.",
    );
    let rows = [
        ["Name", "Region", "Total"],
        ["Alpha", "North", "10"],
        ["Beta", "South", "25"],
    ];
    for (i, r) in rows.iter().enumerate() {
        let y = 700.0 - 16.0 * i as f32;
        for (c, cell) in r.iter().enumerate() {
            text(&mut o, 72.0 + 150.0 * c as f32, y, 11.0, cell);
        }
    }
    text(
        &mut o,
        72.0,
        620.0,
        11.0,
        "That is all the data we have for this quarter so far.",
    );
    bytes(build(vec![(o, None)]))
}

fn run(b: &[u8]) -> trovato_doc_convert::Conversion {
    convert(b, DocKind::Pdf, &Limits::default()).expect("converts")
}

#[test]
fn one_column_matches_golden() {
    let b = one_column();
    assert_eq!(detect(&b, "x.pdf"), Some(DocKind::Pdf));
    let out = run(&b);
    golden("pdf_one_column.md", &out.markdown);
    assert_eq!(out.report.pages, Some(1));
    assert!(out.report.warnings.is_empty(), "{:?}", out.report.warnings);
    assert!(out.markdown.contains("# Annual Report"));
    assert!(out.markdown.contains("## Overview"));
    assert!(out.markdown.contains("running through"), "hyphen joined");
}

#[test]
fn two_columns_read_left_then_right() {
    let out = run(&two_column());
    golden("pdf_two_column.md", &out.markdown);
    let at = |s: &str| out.markdown.find(s).expect(s);
    assert!(at("Left column line four") < at("Right column line one"));
    assert!(at("Two Columns") < at("Left column line one"));
}

#[test]
fn aligned_rows_become_a_table() {
    let out = run(&table());
    golden("pdf_table.md", &out.markdown);
    assert!(out.markdown.contains("| Name | Region | Total |"));
    assert!(out.report.warnings.is_empty(), "{:?}", out.report.warnings);
}

#[test]
fn misaligned_rows_stay_paragraphs_with_a_warning() {
    let mut o = Vec::new();
    for (i, xs) in [[72.0, 220.0], [72.0, 300.0], [72.0, 260.0]]
        .iter()
        .enumerate()
    {
        let y = 700.0 - 16.0 * i as f32;
        text(&mut o, xs[0], y, 11.0, "left cell");
        text(&mut o, xs[1], y, 11.0, "right cell");
    }
    let out = run(&bytes(build(vec![(o, None)])));
    assert!(!out.markdown.contains("| --- |"));
    assert!(
        out.report.warnings.iter().any(|w| w.starts_with("page 1:")),
        "{:?}",
        out.report.warnings
    );
}

#[test]
fn image_only_pdf_needs_ocr() {
    let mut o = Vec::new();
    place_image(&mut o, 72.0, 400.0, 300.0);
    let err = convert(
        &bytes(build(vec![(o, Some(rgb_image()))])),
        DocKind::Pdf,
        &Limits::default(),
    )
    .expect_err("needs ocr");
    assert_eq!(err, ConvertError::NeedsOcr);
}

#[test]
fn images_are_extracted_and_referenced_in_place() {
    let mut o = Vec::new();
    text(
        &mut o,
        72.0,
        740.0,
        11.0,
        "Text above the picture, enough characters to be a real page.",
    );
    place_image(&mut o, 72.0, 600.0, 100.0);
    text(
        &mut o,
        72.0,
        560.0,
        11.0,
        "Text below the picture, also enough characters for a real page.",
    );
    let out = run(&bytes(build(vec![(o, Some(rgb_image()))])));
    assert_eq!(out.images.len(), 1);
    assert_eq!(out.images[0].mime, "image/png");
    assert!(out.images[0].bytes.starts_with(b"\x89PNG"));
    let a = out.markdown.find("Text above").expect("above");
    let i = out
        .markdown
        .find("![image](page1-image1.png)")
        .expect("image");
    let b = out.markdown.find("Text below").expect("below");
    assert!(a < i && i < b, "{}", out.markdown);
}

#[test]
fn jpeg_images_pass_through() {
    let mut o = Vec::new();
    text(
        &mut o,
        72.0,
        740.0,
        11.0,
        "A page with a JPEG on it and enough text to count as text.",
    );
    place_image(&mut o, 72.0, 600.0, 100.0);
    let jpeg = Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => 1, "Height" => 1,
            "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8, "Filter" => "DCTDecode",
        },
        vec![0xFF, 0xD8, 0xFF, 0xD9],
    );
    let out = run(&bytes(build(vec![(o, Some(jpeg))])));
    assert_eq!(out.images.len(), 1);
    assert_eq!(out.images[0].mime, "image/jpeg");
    assert_eq!(out.images[0].bytes, vec![0xFF, 0xD8, 0xFF, 0xD9]);
}

#[test]
fn repeated_headers_and_footers_are_dropped() {
    let pages: Vec<_> = (1..=4)
        .map(|n| {
            let mut o = Vec::new();
            text(&mut o, 72.0, 760.0, 9.0, "Quarterly Review");
            text(
                &mut o,
                72.0,
                700.0,
                11.0,
                &format!("Body text of page number {n} sits in the middle."),
            );
            text(&mut o, 300.0, 30.0, 9.0, &format!("Page {n}"));
            (o, None)
        })
        .collect();
    let out = run(&bytes(build(pages)));
    assert!(
        !out.markdown.contains("Quarterly Review"),
        "{}",
        out.markdown
    );
    assert!(!out.markdown.contains("Page 2"), "{}", out.markdown);
    for n in 1..=4 {
        assert!(out.markdown.contains(&format!("page number {n}")));
    }
    assert_eq!(out.report.pages, Some(4));
}

#[test]
fn truncated_pdf_is_malformed() {
    let b = one_column();
    let err = convert(&b[..b.len() / 3], DocKind::Pdf, &Limits::default()).expect_err("malformed");
    assert!(matches!(err, ConvertError::Malformed(_)), "{err:?}");
}

#[test]
fn page_limit_is_refused() {
    let pages: Vec<_> = (0..600)
        .map(|_| {
            let mut o = Vec::new();
            text(&mut o, 72.0, 700.0, 11.0, "x");
            (o, None)
        })
        .collect();
    let b = bytes(build(pages));
    let err = convert(&b, DocKind::Pdf, &Limits::default()).expect_err("too many");
    assert_eq!(err, ConvertError::TooManyPages(500));
    let limits = Limits {
        max_pages: 600,
        ..Limits::default()
    };
    assert_eq!(
        convert(&b, DocKind::Pdf, &limits)
            .expect("at the limit")
            .report
            .pages,
        Some(600)
    );
}

#[test]
fn input_size_limit_applies_before_parsing() {
    let limits = Limits {
        max_input_bytes: 100,
        ..Limits::default()
    };
    assert_eq!(
        convert(&one_column(), DocKind::Pdf, &limits).expect_err("too large"),
        ConvertError::TooLarge
    );
}

#[test]
fn a_content_stream_that_inflates_past_the_limit_is_refused() {
    let mut doc = build(vec![(Vec::new(), None)]);
    // 8 MiB of blanks deflates to a few kilobytes.
    let mut s = Stream::new(dictionary! {}, vec![b' '; 8 * 1024 * 1024]);
    s.compress().expect("compress");
    let id = doc.add_object(s);
    let page = *doc.get_pages().values().next().expect("page");
    doc.get_object_mut(page)
        .and_then(Object::as_dict_mut)
        .expect("dict")
        .set("Contents", id);
    let b = bytes(doc);
    assert!(b.len() < 100_000);
    let limits = Limits {
        max_uncompressed_bytes: 1024 * 1024,
        ..Limits::default()
    };
    assert_eq!(
        convert(&b, DocKind::Pdf, &limits).expect_err("bomb"),
        ConvertError::TooLarge
    );
}

fn encrypt(user: &str) -> Vec<u8> {
    use lopdf::{EncryptionState, EncryptionVersion, Permissions};
    let mut doc = Document::load_mem(&one_column()).expect("load");
    doc.trailer.set(
        "ID",
        vec![
            Object::string_literal("0123456789abcdef"),
            Object::string_literal("0123456789abcdef"),
        ],
    );
    let version = EncryptionVersion::V2 {
        document: &doc,
        owner_password: "owner",
        user_password: user,
        key_length: 128,
        permissions: Permissions::all(),
    };
    let state = EncryptionState::try_from(version).expect("state");
    doc.encrypt(&state).expect("encrypt");
    bytes(doc)
}

#[test]
fn encrypted_pdf_is_refused() {
    let err = convert(&encrypt("secret"), DocKind::Pdf, &Limits::default()).expect_err("encrypted");
    assert_eq!(err, ConvertError::Malformed("encrypted".into()));
}

#[test]
fn pdf_with_an_empty_user_password_opens() {
    let out = run(&encrypt(""));
    assert!(out.markdown.contains("# Annual Report"), "{}", out.markdown);
}

#[test]
fn mutated_pdfs_never_panic() {
    let base = one_column();
    let mut rng = StdRng::seed_from_u64(0x5eed_297b);
    for i in 0..500 {
        let mut b = base.clone();
        match i % 4 {
            0 => {
                let n = rng.gen_range(1..=8);
                for _ in 0..n {
                    let at = rng.gen_range(0..b.len());
                    b[at] = rng.gen_range(0..=255u8);
                }
            }
            1 => b.truncate(rng.gen_range(0..b.len())),
            2 => {
                let at = rng.gen_range(0..b.len());
                let len = rng.gen_range(1..64).min(b.len() - at);
                b.drain(at..at + len);
            }
            _ => {
                let at = rng.gen_range(0..b.len());
                let junk: Vec<u8> = (0..rng.gen_range(1..32))
                    .map(|_| rng.gen_range(0..=255u8))
                    .collect();
                b.splice(at..at, junk);
            }
        }
        // Any outcome but a panic is fine.
        let _ = convert(&b, DocKind::Pdf, &Limits::default());
    }
}
