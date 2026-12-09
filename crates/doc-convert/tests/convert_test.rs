#![allow(clippy::unwrap_used, clippy::expect_used)] // tests assert by panicking
//! Golden, limit and malformed input tests for the converter.

mod common;

use std::path::PathBuf;

use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use trovato_doc_convert::{ConvertError, DocKind, Limits, convert, detect};
use zip::CompressionMethod::{Deflated, Stored};

fn dir(sub: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join(sub)
}

/// Compare to `tests/golden/<name>`, or rewrite it when `UPDATE_GOLDEN=1`.
fn golden(name: &str, actual: &str) {
    let path = dir("golden").join(name);
    if std::env::var("UPDATE_GOLDEN").as_deref() == Ok("1") {
        std::fs::write(&path, actual).expect("write golden");
        return;
    }
    let want = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("{}: {e} (run with UPDATE_GOLDEN=1)", path.display()));
    assert_eq!(actual, want, "golden mismatch for {name}");
}

fn run(bytes: &[u8], kind: DocKind) -> trovato_doc_convert::Conversion {
    convert(bytes, kind, &Limits::default()).expect("conversion succeeds")
}

#[test]
fn docx_matches_golden() {
    let out = run(&common::docx(Deflated), DocKind::Docx);
    golden("docx.md", &out.markdown);
    assert_eq!(out.images.len(), 1);
    assert_eq!(out.images[0].name, "image1.png");
    assert_eq!(out.images[0].mime, "image/png");
    assert_eq!(out.images[0].bytes, common::PNG);
    assert!(out.report.warnings.is_empty(), "{:?}", out.report.warnings);
    assert_eq!(out.report.words, 40);
}

#[test]
fn odt_matches_golden() {
    let out = run(&common::odt(Deflated), DocKind::Odt);
    golden("odt.md", &out.markdown);
    assert_eq!(out.images.len(), 1);
    assert_eq!(out.images[0].bytes, common::PNG);
    assert_eq!(out.report.words, 40);
    assert!(out.report.warnings.is_empty(), "{:?}", out.report.warnings);
}

#[test]
fn docx_and_odt_agree_on_structure() {
    // The two fixtures have the same shape, so their Markdown is the same
    // except for the image name.
    let a = run(&common::docx(Deflated), DocKind::Docx).markdown;
    let b = run(&common::odt(Deflated), DocKind::Odt).markdown;
    assert_eq!(a, b);
}

#[test]
fn html_matches_golden() {
    let bytes = std::fs::read(dir("fixtures").join("sample.html")).expect("fixture");
    let out = run(&bytes, DocKind::Html);
    golden("html.md", &out.markdown);
    let md = &out.markdown;
    for banned in [
        "alert",
        "color: red",
        "evil",
        "iframe",
        "<form",
        "javascript",
    ] {
        assert!(!md.contains(banned), "{banned} leaked into {md}");
    }
    assert!(out.images.is_empty());
}

#[test]
fn plain_text_matches_golden() {
    let bytes = std::fs::read(dir("fixtures").join("sample.txt")).expect("fixture");
    let out = run(&bytes, DocKind::PlainText);
    golden("text.md", &out.markdown);
    assert!(!out.markdown.contains('\r'));
}

#[test]
fn plain_text_replaces_invalid_utf8_with_a_warning() {
    let out = run(b"ok \xff\xfe bytes\n", DocKind::PlainText);
    assert!(out.markdown.contains('\u{fffd}'));
    assert_eq!(out.report.warnings.len(), 1);
}

#[test]
fn merged_and_nested_tables_warn() {
    let w = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"";
    let body = format!(
        "<w:document {w}><w:body><w:tbl><w:tr>\
<w:tc><w:tcPr><w:gridSpan w:val=\"2\"/></w:tcPr><w:p><w:r><w:t>Wide</w:t></w:r></w:p></w:tc>\
<w:tc><w:tbl><w:tr><w:tc><w:p><w:r><w:t>Inner</w:t></w:r></w:p></w:tc></w:tr></w:tbl></w:tc>\
</w:tr></w:tbl></w:body></w:document>"
    );
    let zip = common::zip(&[("word/document.xml", body.as_bytes())], Deflated);
    let out = run(&zip, DocKind::Docx);
    assert!(out.markdown.contains("| Wide |"), "{}", out.markdown);
    assert!(out.markdown.contains("Inner"));
    assert_eq!(out.report.warnings.len(), 2, "{:?}", out.report.warnings);
}

#[test]
fn detect_uses_magic_and_extension() {
    assert_eq!(
        detect(&common::docx(Deflated), "x.bin"),
        Some(DocKind::Docx)
    );
    assert_eq!(detect(&common::odt(Stored), "x.docx"), Some(DocKind::Odt));
    assert_eq!(detect(b"%PDF-1.7 ...", "x.txt"), Some(DocKind::Pdf));
    assert_eq!(detect(b"<p>hi</p>", "page.HTM"), Some(DocKind::Html));
    assert_eq!(detect(b"<!DOCTYPE html><p>", "page"), Some(DocKind::Html));
    assert_eq!(detect(b"hello", "notes.txt"), Some(DocKind::PlainText));
    assert_eq!(detect(&[0, 1, 2, 3], "x.dat"), None);
    // A ZIP that is neither format.
    let other = common::zip(&[("a.txt", b"a")], Deflated);
    assert_eq!(detect(&other, "a.zip"), None);
}

#[test]
fn pdf_header_alone_is_malformed() {
    // PDF used to be refused as unsupported; it is converted now, so a bare
    // header with no body is a damaged document.
    let err = convert(b"%PDF-1.7", DocKind::Pdf, &Limits::default()).expect_err("malformed");
    assert!(matches!(err, ConvertError::Malformed(_)), "{err:?}");
}

#[test]
fn oversized_input_is_refused_before_parsing() {
    let limits = Limits {
        max_input_bytes: 10,
        ..Limits::default()
    };
    let err = convert(&[b'a'; 11], DocKind::PlainText, &limits).expect_err("too large");
    assert_eq!(err, ConvertError::TooLarge);
}

#[test]
fn truncated_docx_is_malformed() {
    let err = convert(&common::truncated_docx(), DocKind::Docx, &Limits::default())
        .expect_err("malformed");
    assert!(matches!(err, ConvertError::Malformed(_)), "{err:?}");
}

#[test]
fn compression_bomb_is_refused() {
    let err = convert(&common::bomb(), DocKind::Docx, &Limits::default()).expect_err("bomb");
    assert_eq!(err, ConvertError::ZipBomb);
}

#[test]
fn too_many_entries_is_refused() {
    let err =
        convert(&common::many_entries(), DocKind::Docx, &Limits::default()).expect_err("too many");
    assert_eq!(err, ConvertError::ZipBomb);
}

#[test]
fn declared_total_over_the_limit_is_refused_before_inflating() {
    let limits = Limits {
        max_uncompressed_bytes: 1000,
        ..Limits::default()
    };
    let err = convert(&common::docx(Stored), DocKind::Docx, &limits).expect_err("too big");
    assert_eq!(err, ConvertError::ZipBomb);
}

#[test]
fn a_lying_header_is_caught_while_inflating() {
    // Declare 100 bytes in both headers for an entry that inflates to 1 MB,
    // with the ratio check relaxed so only the byte count can catch it.
    let mut bytes = common::bomb();
    let real = 1_000_000u32.to_le_bytes();
    let fake = 100u32.to_le_bytes();
    let mut patched = 0;
    for i in 0..bytes.len().saturating_sub(4) {
        if bytes[i..i + 4] == real {
            bytes[i..i + 4].copy_from_slice(&fake);
            patched += 1;
        }
    }
    assert_eq!(patched, 2, "local and central header");
    let limits = Limits {
        max_uncompressed_bytes: 10_000,
        max_compression_ratio: u64::MAX,
        ..Limits::default()
    };
    match convert(&bytes, DocKind::Docx, &limits) {
        // The zip crate refuses a size that disagrees with the stream as
        // well (`Malformed`); the converter's own byte count is the second
        // layer. Either way the lie must not be converted.
        Err(ConvertError::ZipBomb | ConvertError::Malformed(_)) => {}
        other => panic!("expected the lie to be refused, got {other:?}"),
    }
}

#[test]
fn bad_xml_is_malformed_not_a_panic() {
    let zip = common::zip(
        &[("word/document.xml", b"<w:document><w:body></w:document>")],
        Deflated,
    );
    let err = convert(&zip, DocKind::Docx, &Limits::default()).expect_err("bad xml");
    assert!(matches!(err, ConvertError::Malformed(_)), "{err:?}");
    let zip = common::zip(&[("content.xml", b"not xml <<")], Deflated);
    assert!(convert(&zip, DocKind::Odt, &Limits::default()).is_err());
    let zip = common::zip(&[("a", b"a")], Deflated);
    assert!(matches!(
        convert(&zip, DocKind::Docx, &Limits::default()),
        Err(ConvertError::Malformed(_))
    ));
}

#[test]
fn image_path_traversal_is_dropped() {
    let w = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" \
xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" \
xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\"";
    let body = format!(
        "<w:document {w}><w:body><w:p><w:r><a:blip r:embed=\"rId1\"/></w:r></w:p></w:body></w:document>"
    );
    let rels = "<Relationships><Relationship Id=\"rId1\" Type=\"image\" Target=\"../media/a.png\"/></Relationships>";
    let zip = common::zip(
        &[
            ("word/document.xml", body.as_bytes()),
            ("word/_rels/document.xml.rels", rels.as_bytes()),
            // The entry the unsafe target would name exists, so only the
            // path guard keeps it out.
            ("word/../media/a.png", common::PNG),
            ("media/a.png", common::PNG),
        ],
        Deflated,
    );
    let out = run(&zip, DocKind::Docx);
    assert!(out.images.is_empty());
    assert_eq!(out.report.warnings.len(), 1);
    assert!(out.report.warnings[0].contains("unsafe path"));
}

#[test]
fn deeply_nested_html_is_refused_quickly() {
    let html = format!("{}x{}", "<div>".repeat(200_000), "</div>".repeat(200_000));
    let err = convert(html.as_bytes(), DocKind::Html, &Limits::default()).expect_err("too deep");
    assert!(matches!(err, ConvertError::Malformed(_)), "{err:?}");
}

#[test]
fn moderately_nested_html_converts() {
    let html = format!("{}deep{}", "<div>".repeat(300), "</div>".repeat(300));
    let out = run(html.as_bytes(), DocKind::Html);
    assert!(out.markdown.contains("deep"));
    // Unclosed paragraphs and list items do not count as nesting.
    let sloppy = "<li>x".repeat(5000);
    assert!(convert(sloppy.as_bytes(), DocKind::Html, &Limits::default()).is_ok());
}

#[test]
fn repeated_table_cells_in_odt_do_not_expand() {
    let content = "<office:document-content \
xmlns:office=\"o\" xmlns:text=\"t\" xmlns:table=\"b\"><office:body><office:text>\
<table:table><table:table-row table:number-rows-repeated=\"1000000000\">\
<table:table-cell table:number-columns-repeated=\"1000000000\"/></table:table-row></table:table>\
<text:p><text:s text:c=\"1000000000\"/>done</text:p></office:text></office:body></office:document-content>";
    let zip = common::zip(&[("content.xml", content.as_bytes())], Deflated);
    let out = run(&zip, DocKind::Odt);
    assert!(out.markdown.contains("done"));
}

/// Flip, insert, delete or truncate a few bytes.
fn mutate_bytes(rng: &mut StdRng, b: &mut Vec<u8>) {
    for _ in 0..rng.gen_range(1..=8) {
        if b.is_empty() {
            break;
        }
        let i = rng.gen_range(0..b.len());
        match rng.gen_range(0..4) {
            0 => b[i] = rng.r#gen(),
            1 => b.insert(i, rng.r#gen()),
            2 => {
                b.remove(i);
            }
            _ => b.truncate(i),
        }
    }
}

/// 500 mutations of the whole archive with a fixed seed. Ok or Err are both
/// fine; a panic fails the test.
fn mutate_many(base: &[u8], seed: u64, kind: DocKind) {
    let mut rng = StdRng::seed_from_u64(seed);
    let limits = Limits::default();
    for _ in 0..500 {
        let mut b = base.to_vec();
        mutate_bytes(&mut rng, &mut b);
        let _ = convert(&b, kind, &limits);
    }
}

#[test]
fn mutated_docx_never_panics() {
    mutate_many(&common::docx(Deflated), 0x00B2_97AB, DocKind::Docx);
}

/// The archive CRC rejects most whole archive mutations before the XML is
/// read, so also mutate one part at a time and rezip it with a fresh CRC.
#[test]
fn mutated_docx_parts_reach_the_parsers_and_never_panic() {
    let mut rng = StdRng::seed_from_u64(0x00B2_97AC);
    let limits = Limits::default();
    let base = common::docx_parts();
    let (mut ok, mut err) = (0, 0);
    for _ in 0..500 {
        let mut parts = base.clone();
        let i = rng.gen_range(0..parts.len() - 1);
        mutate_bytes(&mut rng, &mut parts[i].1);
        let refs: Vec<(&str, &[u8])> = parts.iter().map(|(n, b)| (*n, b.as_slice())).collect();
        match convert(&common::zip(&refs, Stored), DocKind::Docx, &limits) {
            Ok(_) => ok += 1,
            Err(_) => err += 1,
        }
    }
    // Some mutations survive and some are refused: both paths ran.
    assert!(ok > 0 && err > 0, "ok {ok}, err {err}");
}

#[test]
fn mutated_odt_and_html_never_panic() {
    mutate_many(&common::odt(Deflated), 0x00B2_97AD, DocKind::Odt);
    let html = std::fs::read(dir("fixtures").join("sample.html")).expect("fixture");
    mutate_many(&html, 0x00B2_97AE, DocKind::Html);
}

/// With `DOC_CONVERT_FIXTURE_DIR` set, write the generated fixtures there so
/// the CLI can be pointed at them.
#[test]
fn write_fixtures_when_asked() {
    let Ok(d) = std::env::var("DOC_CONVERT_FIXTURE_DIR") else {
        return;
    };
    std::fs::create_dir_all(&d).expect("create dir");
    let d = PathBuf::from(d);
    std::fs::write(d.join("fixture.docx"), common::docx(Deflated)).expect("write");
    std::fs::write(d.join("fixture.odt"), common::odt(Deflated)).expect("write");
    std::fs::write(d.join("truncated.docx"), common::truncated_docx()).expect("write");
    std::fs::write(d.join("bomb.docx"), common::bomb()).expect("write");
}

const WNS: &str = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" \
xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" \
xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\"";

fn docx_with(body: &str, extra: &[(&str, &[u8])]) -> Vec<u8> {
    let doc = format!("<w:document {WNS}><w:body>{body}</w:body></w:document>");
    let mut parts: Vec<(&str, &[u8])> = vec![("word/document.xml", doc.as_bytes())];
    parts.extend_from_slice(extra);
    common::zip(&parts, Deflated)
}

#[test]
fn links_with_hidden_scheme_characters_are_dropped() {
    let out = run(
        b"<p><a href=\"java&#10;script:alert(1)\">x</a> <a href=\"da&#9;ta:text/html,y\">y</a></p>",
        DocKind::Html,
    );
    assert!(!out.markdown.contains("script:"), "{}", out.markdown);
    assert!(!out.markdown.contains("ta:text"), "{}", out.markdown);
    assert!(out.markdown.contains('x') && out.markdown.contains('y'));
}

#[test]
fn text_box_paragraph_does_not_swallow_the_outer_paragraph() {
    let body = "<w:p><w:r><w:t>Hello </w:t></w:r><w:r><w:pict><w:txbxContent>\
<w:p><w:r><w:t>Boxed</w:t></w:r></w:p></w:txbxContent></w:pict></w:r>\
<w:r><w:t>World</w:t></w:r></w:p>";
    let out = run(&docx_with(body, &[]), DocKind::Docx);
    assert!(out.markdown.contains("Boxed"), "{}", out.markdown);
    assert!(out.markdown.contains("Hello"), "{}", out.markdown);
    assert!(out.markdown.contains("World"), "{}", out.markdown);
}

#[test]
fn a_footnote_cited_twice_is_stored_once() {
    let body = "<w:p><w:r><w:t>A</w:t></w:r><w:r><w:footnoteReference w:id=\"2\"/></w:r>\
<w:r><w:t>B</w:t></w:r><w:r><w:footnoteReference w:id=\"2\"/></w:r></w:p>";
    let notes = format!(
        "<w:footnotes {WNS}><w:footnote w:id=\"2\"><w:p><w:r><w:t>Once</w:t></w:r></w:p></w:footnote></w:footnotes>"
    );
    let out = run(
        &docx_with(body, &[("word/footnotes.xml", notes.as_bytes())]),
        DocKind::Docx,
    );
    assert_eq!(out.markdown.matches("[^1]: Once").count(), 1);
    assert!(!out.markdown.contains("[^2]"), "{}", out.markdown);
}

#[test]
fn an_image_used_twice_is_extracted_once_and_both_references_stay() {
    let body =
        "<w:p><w:r><a:blip r:embed=\"rId1\"/></w:r><w:r><a:blip r:embed=\"rId1\"/></w:r></w:p>";
    let rels = "<Relationships><Relationship Id=\"rId1\" Type=\"image\" Target=\"media/a.png\"/></Relationships>";
    let out = run(
        &docx_with(
            body,
            &[
                ("word/_rels/document.xml.rels", rels.as_bytes()),
                ("word/media/a.png", common::PNG),
            ],
        ),
        DocKind::Docx,
    );
    assert_eq!(out.images.len(), 1);
    assert_eq!(out.markdown.matches("![").count(), 2, "{}", out.markdown);
    assert_eq!(out.images[0].bytes, common::PNG);
}

#[test]
fn outline_level_nine_is_body_text() {
    let body = "<w:p><w:pPr><w:outlineLvl w:val=\"9\"/></w:pPr><w:r><w:t>Body</w:t></w:r></w:p>";
    let out = run(&docx_with(body, &[]), DocKind::Docx);
    assert_eq!(out.markdown, "Body\n");
}

#[test]
fn a_pipe_in_a_cell_is_escaped_once() {
    let out = run(
        b"<table><tr><td>a|b</td><td>c</td></tr></table>",
        DocKind::Html,
    );
    assert!(out.markdown.contains("| a\\|b | c |"), "{}", out.markdown);
}

#[test]
fn a_very_wide_table_is_cut_with_a_warning() {
    // Distinct cell text keeps the XML from compressing past the ratio limit.
    let cells: String = (0..1000)
        .map(|i| {
            format!(
                "<w:tc><w:p><w:r><w:t>c{i}x{}</w:t></w:r></w:p></w:tc>",
                i * 7919
            )
        })
        .collect();
    let body = format!("<w:tbl><w:tr>{cells}</w:tr><w:tr>{cells}</w:tr></w:tbl>");
    let out = run(&docx_with(&body, &[]), DocKind::Docx);
    assert_eq!(
        out.markdown.lines().next().map(|l| l.matches('|').count()),
        Some(129)
    );
    assert_eq!(out.report.warnings.len(), 1);
}

#[test]
fn html_that_would_stall_the_parser_is_refused_fast() {
    let start = std::time::Instant::now();
    // Unterminated tags must not make the nesting scan quadratic.
    let open = "<b".repeat(2_000_000);
    let _ = convert(open.as_bytes(), DocKind::Html, &Limits::default());
    // Self-closing slashes do not stop a div from opening in HTML.
    let slashed = "<div/>".repeat(100_000);
    let err = convert(slashed.as_bytes(), DocKind::Html, &Limits::default()).expect_err("deep");
    assert!(matches!(err, ConvertError::Malformed(_)));
    assert!(start.elapsed().as_secs() < 30);
}

#[test]
fn nested_block_quotes_do_not_multiply_output() {
    let html = format!(
        "{}{}{}",
        "<blockquote>".repeat(100),
        "<p>a</p>".repeat(1000),
        "</blockquote>".repeat(100)
    );
    let out = run(html.as_bytes(), DocKind::Html);
    assert!(out.markdown.len() < 100_000, "{}", out.markdown.len());
    assert!(
        out.report
            .warnings
            .iter()
            .any(|w| w.contains("block quotes"))
    );
}

#[test]
fn detect_handles_cut_characters_directories_and_other_odf() {
    let mut text = vec![b'a'; 2047];
    text.extend_from_slice("é".as_bytes());
    assert_eq!(detect(&text, "notes"), Some(DocKind::PlainText));
    assert_eq!(detect(b"hello", "v1.2/notes"), Some(DocKind::PlainText));
    let ods = common::zip(
        &[
            (
                "mimetype",
                b"application/vnd.oasis.opendocument.spreadsheet",
            ),
            ("content.xml", b"<x/>"),
        ],
        // ODF stores `mimetype` uncompressed; detection reads only that form.
        Stored,
    );
    assert_eq!(detect(&ods, "sheet.ods"), None);
}

// Regression tests for limits, text fidelity and format details.

fn odt_with(body: &str, styles: &str) -> Vec<u8> {
    let content = format!(
        "<office:document-content xmlns:office=\"o\" xmlns:text=\"t\" xmlns:table=\"b\" \
xmlns:style=\"s\" xmlns:draw=\"d\" xmlns:xlink=\"x\"><office:automatic-styles>{styles}\
</office:automatic-styles><office:body><office:text>{body}</office:text></office:body>\
</office:document-content>"
    );
    common::zip(&[("content.xml", content.as_bytes())], Deflated)
}

#[test]
fn compression_ratio_boundary_is_exact() {
    // 10_000 zero bytes inflate from a handful of packed bytes; a limit of
    // exactly size / packed passes and one below it is refused.
    let big = vec![b'a'; 10_000];
    let doc = format!(
        "<w:document {WNS}><w:body><w:p><w:r><w:t>{}</w:t></w:r></w:p></w:body></w:document>",
        String::from_utf8_lossy(&big)
    );
    let zip = common::zip(&[("word/document.xml", doc.as_bytes())], Deflated);
    let (size, packed) = {
        let mut ar = zip::ZipArchive::new(std::io::Cursor::new(&zip)).expect("zip");
        let f = ar.by_index_raw(0).expect("entry");
        (f.size(), f.compressed_size())
    };
    assert!(size % packed != 0, "fixture must have a fractional ratio");
    let limit = |r| Limits {
        max_compression_ratio: r,
        ..Limits::default()
    };
    // The floor of the ratio is below the true ratio, so it is refused.
    assert_eq!(
        convert(&zip, DocKind::Docx, &limit(size / packed)).expect_err("ratio"),
        ConvertError::ZipBomb
    );
    assert!(convert(&zip, DocKind::Docx, &limit(size.div_ceil(packed))).is_ok());
}

#[test]
fn plain_text_keeps_trailing_whitespace_and_blank_lines() {
    let out = run(b"abc  \r\n\r\n", DocKind::PlainText);
    assert_eq!(out.markdown, "abc  \n\n");
    assert_eq!(run(b"abc", DocKind::PlainText).markdown, "abc");
    assert_eq!(run(b"  \n", DocKind::PlainText).markdown, "  \n");
    assert_eq!(run(b"a\rb", DocKind::PlainText).markdown, "a\nb");
}

#[test]
fn a_literal_numbered_paragraph_escapes_the_delimiter() {
    let out = run(
        &docx_with("<w:p><w:r><w:t>1. Introduction</w:t></w:r></w:p>", &[]),
        DocKind::Docx,
    );
    assert_eq!(out.markdown, "1\\. Introduction\n");
}

#[test]
fn a_table_in_a_block_quote_is_capped_before_padding() {
    let wide: String = (0..400).map(|i| format!("<td>c{i}</td>")).collect();
    let rows: String = (0..50).map(|i| format!("<tr><td>r{i}</td></tr>")).collect();
    let html = format!("<blockquote><table><tr>{wide}</tr>{rows}</table></blockquote>");
    let out = run(html.as_bytes(), DocKind::Html);
    let first = out.markdown.lines().next().expect("a line");
    assert_eq!(first.matches('|').count(), 129, "{first}");
    assert!(
        out.report
            .warnings
            .iter()
            .any(|w| w.contains("very large table"))
    );
}

#[test]
fn nesting_guard_follows_tokens_not_text() {
    // Tag-shaped text inside a script or an attribute is not nesting.
    let script = format!("<script>{}</script><p>ok</p>", "<div>".repeat(600));
    assert!(
        run(script.as_bytes(), DocKind::Html)
            .markdown
            .contains("ok")
    );
    let attr = format!("<a title=\"{}\">link</a>", "<div>".repeat(600));
    assert!(
        run(attr.as_bytes(), DocKind::Html)
            .markdown
            .contains("link")
    );
    // Unmatched closes do not offset real opens.
    let html = format!("{}{}x", "</div>".repeat(1000), "<div>".repeat(600));
    assert!(matches!(
        convert(html.as_bytes(), DocKind::Html, &Limits::default()),
        Err(ConvertError::Malformed(_))
    ));
}

#[test]
fn nested_odt_list_inherits_the_style_of_its_parent() {
    let styles = "<text:list-style style:name=\"Mixed\">\
<text:list-level-style-bullet text:level=\"1\"/>\
<text:list-level-style-number text:level=\"2\"/></text:list-style>";
    let body = "<text:list text:style-name=\"Mixed\"><text:list-item><text:p>Top</text:p>\
<text:list><text:list-item><text:p>Child</text:p></text:list-item></text:list>\
</text:list-item></text:list>";
    let out = run(&odt_with(body, styles), DocKind::Odt);
    assert_eq!(out.markdown, "- Top\n    1. Child\n");
}

#[test]
fn an_odt_value_after_a_covered_cell_keeps_its_column() {
    let body = "<table:table><table:table-row>\
<table:table-cell table:number-columns-spanned=\"2\"><text:p>A</text:p></table:table-cell>\
<table:covered-table-cell/><table:table-cell><text:p>B</text:p></table:table-cell>\
</table:table-row></table:table>";
    let out = run(&odt_with(body, ""), DocKind::Odt);
    assert_eq!(out.markdown.lines().next(), Some("| A |  | B |"));
}

#[test]
fn footnote_links_and_images_use_the_footnote_relationships() {
    let notes = format!(
        "<w:footnotes {WNS}><w:footnote w:id=\"1\"><w:p><w:r><a:blip r:embed=\"rId1\"/></w:r>\
<w:hyperlink r:id=\"rId2\"><w:r><w:t>site</w:t></w:r></w:hyperlink></w:p></w:footnote></w:footnotes>"
    );
    let note_rels = "<Relationships>\
<Relationship Id=\"rId1\" Type=\"image\" Target=\"media/note.png\"/>\
<Relationship Id=\"rId2\" Type=\"hyperlink\" Target=\"https://note.example/\" TargetMode=\"External\"/>\
</Relationships>";
    let doc_rels = "<Relationships>\
<Relationship Id=\"rId2\" Type=\"hyperlink\" Target=\"https://body.example/\" TargetMode=\"External\"/>\
</Relationships>";
    let body = "<w:p><w:r><w:t>text</w:t></w:r><w:r><w:footnoteReference w:id=\"1\"/></w:r></w:p>";
    let zip = docx_with(
        body,
        &[
            ("word/footnotes.xml", notes.as_bytes()),
            ("word/_rels/footnotes.xml.rels", note_rels.as_bytes()),
            ("word/_rels/document.xml.rels", doc_rels.as_bytes()),
            ("word/media/note.png", common::PNG),
        ],
    );
    let out = run(&zip, DocKind::Docx);
    assert_eq!(out.images.len(), 1, "{:?}", out.report.warnings);
    assert_eq!(out.images[0].bytes, common::PNG);
    assert!(out.markdown.contains("note.example"), "{}", out.markdown);
    assert!(!out.markdown.contains("body.example"));
}

#[test]
fn many_images_sharing_a_basename_get_distinct_names_quickly() {
    let start = std::time::Instant::now();
    let mut rels = String::from("<Relationships>");
    let mut refs = String::new();
    let mut names: Vec<String> = Vec::new();
    for i in 0..1500 {
        rels.push_str(&format!(
            "<Relationship Id=\"r{i}\" Type=\"image\" Target=\"d{i}/same.png\"/>"
        ));
        refs.push_str(&format!("<w:r><a:blip r:embed=\"r{i}\"/></w:r>"));
        names.push(format!("word/d{i}/same.png"));
    }
    rels.push_str("</Relationships>");
    let body = format!("<w:p>{refs}</w:p>");
    let mut extra: Vec<(&str, &[u8])> = vec![("word/_rels/document.xml.rels", rels.as_bytes())];
    for n in &names {
        extra.push((n.as_str(), common::PNG));
    }
    let out = run(&docx_with(&body, &extra), DocKind::Docx);
    let distinct: std::collections::HashSet<_> = out.images.iter().map(|i| &i.name).collect();
    assert_eq!(out.images.len(), 1500);
    assert_eq!(distinct.len(), 1500);
    assert!(start.elapsed().as_secs() < 20);
}

#[test]
fn a_corrupt_embedded_image_is_a_warning_not_a_crash() {
    let rels = "<Relationships><Relationship Id=\"rId1\" Type=\"image\" Target=\"media/a.png\"/></Relationships>";
    let body =
        "<w:p><w:r><a:blip r:embed=\"rId1\"/></w:r><w:r><a:blip r:embed=\"rId1\"/></w:r></w:p>";
    let doc = format!("<w:document {WNS}><w:body>{body}</w:body></w:document>");
    let mut zip = common::zip(
        &[
            ("word/document.xml", doc.as_bytes()),
            ("word/_rels/document.xml.rels", rels.as_bytes()),
            ("word/media/a.png", &[7u8; 64]),
        ],
        Stored,
    );
    // Stored entry: flip a payload byte so the checksum fails on read.
    let at = zip
        .windows(64)
        .position(|w| w.iter().all(|b| *b == 7))
        .expect("payload");
    zip[at + 10] ^= 0xFF;
    let out = run(&zip, DocKind::Docx);
    assert!(out.images.is_empty());
    assert!(
        out.report
            .warnings
            .iter()
            .any(|w| w.contains("could not be read")),
        "{:?}",
        out.report.warnings
    );
}
