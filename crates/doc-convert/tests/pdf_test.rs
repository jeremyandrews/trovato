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

#[test]
fn a_list_whose_markers_are_separate_runs_is_not_a_table() {
    let mut o = Vec::new();
    for (i, t) in ["First item", "Second item", "Third item"]
        .iter()
        .enumerate()
    {
        let y = 700.0 - 14.0 * i as f32;
        text(&mut o, 72.0, y, 11.0, "•");
        text(&mut o, 90.0, y, 11.0, t);
    }
    let out = run(&bytes(build(vec![(o, None)])));
    assert_eq!(out.markdown, "- First item\n- Second item\n- Third item\n");
}

#[test]
fn a_table_with_a_blank_cell_is_still_a_table() {
    let mut o = Vec::new();
    let rows: [[&str; 3]; 3] = [
        ["Name", "Region", "Total"],
        ["Alpha", "", "10"],
        ["Beta", "South", "25"],
    ];
    for (i, r) in rows.iter().enumerate() {
        let y = 700.0 - 16.0 * i as f32;
        for (c, cell) in r.iter().enumerate().filter(|(_, c)| !c.is_empty()) {
            text(&mut o, 72.0 + 150.0 * c as f32, y, 11.0, cell);
        }
    }
    let out = run(&bytes(build(vec![(o, None)])));
    assert!(
        out.markdown.contains("| Alpha |  | 10 |"),
        "{}",
        out.markdown
    );
}

#[test]
fn a_dropped_running_header_does_not_claim_a_heading_level() {
    let pages: Vec<_> = (1..=4)
        .map(|n| {
            let mut o = Vec::new();
            text(&mut o, 72.0, 760.0, 20.0, "Running Title");
            if n == 1 {
                text(&mut o, 72.0, 720.0, 18.0, "Real Heading");
            }
            for k in 0..3 {
                text(
                    &mut o,
                    72.0,
                    680.0 - 14.0 * k as f32,
                    11.0,
                    &format!("Body line {k} of page {n} with some words in it."),
                );
            }
            text(&mut o, 300.0, 30.0, 9.0, &format!("Page {n}"));
            (o, None)
        })
        .collect();
    let out = run(&bytes(build(pages)));
    assert!(
        out.markdown.contains("\n# Real Heading") || out.markdown.starts_with("# Real Heading"),
        "{}",
        out.markdown
    );
    assert!(!out.markdown.contains("Running Title"));
}

#[test]
fn text_far_apart_on_a_page_converts_quickly() {
    let mut o = Vec::new();
    for i in 0..10 {
        text(
            &mut o,
            0.0,
            700.0 - 14.0 * i as f32,
            11.0,
            "a line of text on the left",
        );
    }
    text(&mut o, 2.0e9, 700.0, 11.0, "far away on the right");
    let _ = convert(
        &bytes(build(vec![(o, None)])),
        DocKind::Pdf,
        &Limits::default(),
    );
}

#[test]
fn unbalanced_saves_past_the_cap_still_restore() {
    let mut o = Vec::new();
    for _ in 0..100 {
        o.push(Operation::new("q", vec![]));
    }
    o.push(Operation::new(
        "cm",
        vec![
            1.into(),
            0.into(),
            0.into(),
            1.into(),
            5000.into(),
            0.into(),
        ],
    ));
    for _ in 0..100 {
        o.push(Operation::new("Q", vec![]));
    }
    text(
        &mut o,
        72.0,
        686.0,
        11.0,
        "• Second item drawn after the saves are all restored",
    );
    let mut first = Vec::new();
    text(
        &mut first,
        72.0,
        700.0,
        11.0,
        "• First item drawn before the saves",
    );
    first.extend(o);
    let out = run(&bytes(build(vec![(first, None)])));
    // A translation that was never undone would nest the second item.
    assert!(
        out.markdown
            .contains("- First item drawn before the saves\n- Second item"),
        "{}",
        out.markdown
    );
}

#[test]
fn an_inline_image_scan_needs_ocr() {
    let mut doc = build(vec![(Vec::new(), None)]);
    let id = doc.add_object(Stream::new(
        dictionary! {},
        b"q 100 0 0 100 0 0 cm BI /W 1 /H 1 /BPC 8 /CS /G ID X EI Q".to_vec(),
    ));
    let page = *doc.get_pages().values().next().expect("page");
    doc.get_object_mut(page)
        .and_then(Object::as_dict_mut)
        .expect("dict")
        .set("Contents", id);
    let err = convert(&bytes(doc), DocKind::Pdf, &Limits::default()).expect_err("needs ocr");
    assert_eq!(err, ConvertError::NeedsOcr);
}

#[test]
fn ordered_lists_and_three_heading_levels() {
    let mut o = Vec::new();
    text(&mut o, 72.0, 750.0, 26.0, "Top");
    text(&mut o, 72.0, 720.0, 20.0, "Middle");
    text(&mut o, 72.0, 695.0, 16.0, "Lower");
    text(&mut o, 72.0, 660.0, 13.5, "Smaller still");
    text(&mut o, 72.0, 630.0, 11.0, "1. First step of the plan");
    text(&mut o, 72.0, 616.0, 11.0, "2. Second step of the plan");
    text(&mut o, 90.0, 602.0, 11.0, "a) A sub step of the second");
    let out = run(&bytes(build(vec![(o, None)])));
    assert_eq!(
        out.markdown,
        "# Top\n\n## Middle\n\n### Lower\n\n### Smaller still\n\n1. First step of the plan\n2. Second step of the plan\n    1. A sub step of the second\n"
    );
}

fn op(name: &str, args: Vec<Object>) -> Operation {
    Operation::new(name, args)
}

fn show(s: &str) -> Operation {
    op(
        "Tj",
        vec![Object::String(s.as_bytes().to_vec(), StringFormat::Literal)],
    )
}

#[test]
fn q_restores_the_font_size_for_text_after_it() {
    let mut o = Vec::new();
    for k in 0..4 {
        text(
            &mut o,
            72.0,
            700.0 - 14.0 * k as f32,
            11.0,
            "Body text line that sets the body size.",
        );
    }
    o.extend([
        op("BT", vec![]),
        op("Tf", vec!["F1".into(), 11.into()]),
        op("q", vec![]),
        op("Tf", vec!["F1".into(), 30.into()]),
        op("Q", vec![]),
        op("Td", vec![72.into(), 600.into()]),
        show("Drawn after the restore with no new size"),
        op("ET", vec![]),
    ]);
    let out = run(&bytes(build(vec![(o, None)])));
    assert!(!out.markdown.contains('#'), "{}", out.markdown);
    assert!(out.markdown.contains("Drawn after the restore"));
}

#[test]
fn a_cyclic_colour_space_is_skipped_not_followed() {
    let mut doc = build(vec![(
        {
            let mut o = Vec::new();
            text(
                &mut o,
                72.0,
                740.0,
                11.0,
                "Text above the picture, enough characters to be a page.",
            );
            place_image(&mut o, 72.0, 600.0, 100.0);
            o
        },
        Some(rgb_image()),
    )]);
    let cyc = doc.new_object_id();
    doc.objects
        .insert(cyc, Object::Array(vec![Object::Reference(cyc)]));
    for obj in doc.objects.values_mut() {
        if let Object::Stream(s) = obj
            && s.dict
                .get(b"Subtype")
                .and_then(Object::as_name)
                .is_ok_and(|n| n == b"Image")
        {
            s.dict.set("ColorSpace", Object::Reference(cyc));
        }
    }
    let out = run(&bytes(doc));
    assert!(out.images.is_empty());
    assert!(
        out.report
            .warnings
            .iter()
            .any(|w| w.contains("page 1") && w.contains("colour space")),
        "{:?}",
        out.report.warnings
    );
}

#[test]
fn a_page_with_no_text_and_no_image_needs_ocr() {
    let o = vec![
        op("re", vec![72.into(), 600.into(), 200.into(), 40.into()]),
        op("f", vec![]),
    ];
    let err = convert(
        &bytes(build(vec![(o, None)])),
        DocKind::Pdf,
        &Limits::default(),
    )
    .expect_err("needs ocr");
    assert_eq!(err, ConvertError::NeedsOcr);
}

#[test]
fn two_columns_drawn_one_word_at_a_time_read_the_same() {
    let want = run(&two_column()).markdown;
    let mut o = Vec::new();
    text(&mut o, 72.0, 750.0, 20.0, "Two Columns");
    let words = |o: &mut Vec<Operation>, x: f32, y: f32, s: &str| {
        let mut at = x;
        for w in s.split(' ') {
            text(o, at, y, 11.0, w);
            at += 5.5 * (w.len() + 1) as f32;
        }
    };
    let n = ["one", "two", "three", "four"];
    let ends = ["is here", "follows", "stays", "ends it"];
    for i in 0..4 {
        let y = 700.0 - 14.0 * i as f32;
        words(
            &mut o,
            72.0,
            y,
            &format!("Left column line {} {}", n[i], ends[i]),
        );
        words(
            &mut o,
            330.0,
            y,
            &format!("Right column line {} {}", n[i], ends[i]),
        );
    }
    let got = run(&bytes(build(vec![(o, None)]))).markdown;
    assert_eq!(got, want);
}

#[test]
fn centred_numbered_statements_are_not_running_headers() {
    let pages: Vec<_> = (1..=3)
        .map(|n| {
            let mut o = Vec::new();
            text(&mut o, 250.0, 400.0, 11.0, &format!("Amount {n}"));
            (o, None)
        })
        .collect();
    let out = run(&bytes(build(pages)));
    for n in 1..=3 {
        assert!(
            out.markdown.contains(&format!("Amount {n}")),
            "{}",
            out.markdown
        );
    }
}

#[test]
fn a_wide_sparse_table_is_not_expanded() {
    let mut o = Vec::new();
    for c in 0..40 {
        text(&mut o, 10.0 + 14.0 * c as f32, 700.0, 6.0, "ab");
    }
    for r in 1..4 {
        text(&mut o, 10.0, 700.0 - 10.0 * r as f32, 6.0, "ab");
        text(&mut o, 150.0, 700.0 - 10.0 * r as f32, 6.0, "cd");
    }
    let out = run(&bytes(build(vec![(o, None)])));
    assert!(
        out.markdown.lines().all(|l| l.matches('|').count() <= 4),
        "{}",
        out.markdown
    );
}

#[test]
fn repeated_placements_of_one_image_are_capped() {
    let mut o = Vec::new();
    text(
        &mut o,
        72.0,
        740.0,
        11.0,
        "Text above the pictures, enough characters to be a page.",
    );
    for _ in 0..20_050 {
        place_image(&mut o, 72.0, 600.0, 10.0);
    }
    let out = run(&bytes(build(vec![(o, Some(rgb_image()))])));
    assert_eq!(out.markdown.matches("![image]").count(), 20_000);
    assert!(
        out.report
            .warnings
            .iter()
            .any(|w| w.contains("image placements")),
        "{:?}",
        out.report.warnings
    );
}

#[test]
fn flate_images_with_row_predictors_are_extracted() {
    // Row 0 uses Sub, row 1 uses Up; the inflated data carries a filter byte per row.
    let mut raw = vec![1, 10, 10, 10];
    raw.extend([0; 21]);
    for _ in 1..8 {
        raw.push(2);
        raw.extend([1; 24]);
    }
    let mut s = Stream::new(
        dictionary! {
            "Type" => "XObject", "Subtype" => "Image", "Width" => 8, "Height" => 8,
            "ColorSpace" => "DeviceRGB", "BitsPerComponent" => 8,
        },
        raw,
    );
    s.compress().expect("compress");
    s.dict.set(
        "DecodeParms",
        dictionary! { "Predictor" => 15, "Colors" => 3, "Columns" => 8, "BitsPerComponent" => 8 },
    );
    let mut o = Vec::new();
    text(
        &mut o,
        72.0,
        740.0,
        11.0,
        "Text above the picture, enough characters to be a page.",
    );
    place_image(&mut o, 72.0, 600.0, 100.0);
    let out = run(&bytes(build(vec![(o, Some(s))])));
    assert_eq!(out.images.len(), 1, "{:?}", out.report.warnings);
    let dec = png::Decoder::new(std::io::Cursor::new(out.images[0].bytes.clone()));
    let mut r = dec.read_info().expect("png");
    let mut buf = vec![0; r.output_buffer_size().expect("size")];
    r.next_frame(&mut buf).expect("frame");
    let want: Vec<u8> = (0..8u8).flat_map(|r| vec![10 + r; 24]).collect();
    assert_eq!(buf, want);
}

#[test]
fn a_masked_image_warns_that_transparency_is_lost() {
    let mut img = rgb_image();
    img.dict.set("SMask", 99);
    let mut o = Vec::new();
    text(
        &mut o,
        72.0,
        740.0,
        11.0,
        "Text above the picture, enough characters to be a page.",
    );
    place_image(&mut o, 72.0, 600.0, 100.0);
    let out = run(&bytes(build(vec![(o, Some(img))])));
    assert_eq!(out.images.len(), 1);
    assert!(
        out.report
            .warnings
            .iter()
            .any(|w| w.contains("page 1") && w.contains("transparency")),
        "{:?}",
        out.report.warnings
    );
}
