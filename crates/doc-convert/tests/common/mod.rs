#![allow(clippy::expect_used)] // fixture builders assert by panicking
//! Fixtures built in code with the `zip` writer, so no binary file is
//! committed.

use std::io::Write;

use zip::CompressionMethod;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

/// A 1 by 1 PNG.
pub const PNG: &[u8] = &[
    0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F, 0x15, 0xC4,
    0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0xF8, 0xFF, 0xFF, 0x3F,
    0x00, 0x05, 0xFE, 0x02, 0xFE, 0xA7, 0x35, 0x81, 0x84, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E,
    0x44, 0xAE, 0x42, 0x60, 0x82,
];

fn opts(method: CompressionMethod) -> SimpleFileOptions {
    SimpleFileOptions::default().compression_method(method)
}

/// Write a ZIP from `(name, bytes)` pairs.
pub fn zip(parts: &[(&str, &[u8])], method: CompressionMethod) -> Vec<u8> {
    let mut w = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, bytes) in parts {
        w.start_file(*name, opts(method)).expect("start file");
        w.write_all(bytes).expect("write entry");
    }
    w.finish().expect("finish zip").into_inner()
}

const W: &str = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" \
xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" \
xmlns:wp=\"http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing\" \
xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\"";

fn p(text: &str) -> String {
    format!("<w:p><w:r><w:t xml:space=\"preserve\">{text}</w:t></w:r></w:p>")
}

fn item(num: u32, lvl: u32, text: &str) -> String {
    format!(
        "<w:p><w:pPr><w:pStyle w:val=\"ListParagraph\"/><w:numPr><w:ilvl w:val=\"{lvl}\"/>\
<w:numId w:val=\"{num}\"/></w:numPr></w:pPr><w:r><w:t>{text}</w:t></w:r></w:p>"
    )
}

fn row(cells: [&str; 3]) -> String {
    let cs: String = cells
        .iter()
        .map(|c| format!("<w:tc><w:tcPr/>{}</w:tc>", p(c)))
        .collect();
    format!("<w:tr>{cs}</w:tr>")
}

/// A DOCX with two heading levels, a three level nested list, a numbered
/// list, a 3 by 3 table, a link, an image and a footnote.
pub fn docx(method: CompressionMethod) -> Vec<u8> {
    let parts = docx_parts();
    let refs: Vec<(&str, &[u8])> = parts.iter().map(|(n, b)| (*n, b.as_slice())).collect();
    zip(&refs, method)
}

/// The parts of [`docx`], so a test can change their bytes and rezip them.
pub fn docx_parts() -> Vec<(&'static str, Vec<u8>)> {
    let body = format!(
        "<w:document {W}><w:body>\
<w:p><w:pPr><w:pStyle w:val=\"Heading1\"/></w:pPr><w:r><w:t>Annual Report</w:t></w:r></w:p>\
<w:p><w:r><w:t xml:space=\"preserve\">Plain, </w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>bold</w:t></w:r>\
<w:r><w:t xml:space=\"preserve\"> and </w:t></w:r><w:r><w:rPr><w:i/></w:rPr><w:t>italic</w:t></w:r>\
<w:r><w:t xml:space=\"preserve\"> text with a </w:t></w:r>\
<w:hyperlink r:id=\"rId1\"><w:r><w:t>link</w:t></w:r></w:hyperlink>\
<w:r><w:t>, a note</w:t></w:r><w:r><w:footnoteReference w:id=\"2\"/></w:r><w:r><w:t>.</w:t></w:r></w:p>\
<w:p><w:pPr><w:pStyle w:val=\"Heading2\"/></w:pPr><w:r><w:t>Lists</w:t></w:r></w:p>\
{}{}{}{}{}{}\
<w:p><w:pPr><w:pStyle w:val=\"Heading2\"/></w:pPr><w:r><w:t>Figures</w:t></w:r></w:p>\
<w:tbl>{}{}{}</w:tbl>\
<w:p><w:r><w:drawing><wp:inline><wp:docPr id=\"1\" name=\"Picture 1\" descr=\"A tiny square\"/>\
<a:graphic><a:graphicData><a:blip r:embed=\"rId2\"/></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>\
<w:sectPr/></w:body></w:document>",
        item(1, 0, "Fruit"),
        item(1, 1, "Citrus"),
        item(1, 2, "Orange"),
        item(1, 0, "Vegetables"),
        item(2, 0, "First step"),
        item(2, 0, "Second step"),
        row(["Name", "Qty", "Price"]),
        row(["Apple", "3", "1.50"]),
        row(["Pear", "5", "2.25"]),
    );
    let styles = format!(
        "<w:styles {W}>\
<w:style w:type=\"paragraph\" w:styleId=\"Heading1\"><w:name w:val=\"heading 1\"/><w:pPr><w:outlineLvl w:val=\"0\"/></w:pPr></w:style>\
<w:style w:type=\"paragraph\" w:styleId=\"Heading2\"><w:name w:val=\"heading 2\"/><w:basedOn w:val=\"Heading1\"/><w:pPr><w:outlineLvl w:val=\"1\"/></w:pPr></w:style>\
<w:style w:type=\"paragraph\" w:styleId=\"ListParagraph\"><w:name w:val=\"List Paragraph\"/></w:style>\
</w:styles>"
    );
    let numbering = format!(
        "<w:numbering {W}>\
<w:abstractNum w:abstractNumId=\"0\"><w:lvl w:ilvl=\"0\"><w:numFmt w:val=\"bullet\"/></w:lvl>\
<w:lvl w:ilvl=\"1\"><w:numFmt w:val=\"bullet\"/></w:lvl><w:lvl w:ilvl=\"2\"><w:numFmt w:val=\"bullet\"/></w:lvl></w:abstractNum>\
<w:abstractNum w:abstractNumId=\"1\"><w:lvl w:ilvl=\"0\"><w:numFmt w:val=\"decimal\"/></w:lvl></w:abstractNum>\
<w:num w:numId=\"1\"><w:abstractNumId w:val=\"0\"/></w:num><w:num w:numId=\"2\"><w:abstractNumId w:val=\"1\"/></w:num>\
</w:numbering>"
    );
    let rels = "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
<Relationship Id=\"rId1\" Type=\"hyperlink\" Target=\"https://example.com/report\" TargetMode=\"External\"/>\
<Relationship Id=\"rId2\" Type=\"image\" Target=\"media/image1.png\"/></Relationships>";
    let notes = format!(
        "<w:footnotes {W}>\
<w:footnote w:type=\"separator\" w:id=\"0\"><w:p><w:r><w:separator/></w:r></w:p></w:footnote>\
<w:footnote w:id=\"2\"><w:p><w:r><w:t>See the appendix.</w:t></w:r></w:p></w:footnote></w:footnotes>"
    );
    vec![
        ("[Content_Types].xml", b"<Types/>".to_vec()),
        ("word/document.xml", body.into_bytes()),
        ("word/styles.xml", styles.into_bytes()),
        ("word/numbering.xml", numbering.into_bytes()),
        ("word/_rels/document.xml.rels", rels.as_bytes().to_vec()),
        ("word/footnotes.xml", notes.into_bytes()),
        ("word/media/image1.png", PNG.to_vec()),
    ]
}

/// An ODT of the same shape as [`docx`].
pub fn odt(method: CompressionMethod) -> Vec<u8> {
    let content = "<office:document-content \
xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\" \
xmlns:text=\"urn:oasis:names:tc:opendocument:xmlns:text:1.0\" \
xmlns:table=\"urn:oasis:names:tc:opendocument:xmlns:table:1.0\" \
xmlns:style=\"urn:oasis:names:tc:opendocument:xmlns:style:1.0\" \
xmlns:fo=\"urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0\" \
xmlns:draw=\"urn:oasis:names:tc:opendocument:xmlns:drawing:1.0\" \
xmlns:svg=\"urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0\" \
xmlns:xlink=\"http://www.w3.org/1999/xlink\">\
<office:automatic-styles>\
<style:style style:name=\"T1\" style:family=\"text\"><style:text-properties fo:font-weight=\"bold\"/></style:style>\
<style:style style:name=\"T2\" style:family=\"text\"><style:text-properties fo:font-style=\"italic\"/></style:style>\
<text:list-style style:name=\"Bul\"><text:list-level-style-bullet text:level=\"1\"/>\
<text:list-level-style-bullet text:level=\"2\"/><text:list-level-style-bullet text:level=\"3\"/></text:list-style>\
<text:list-style style:name=\"Num\"><text:list-level-style-number text:level=\"1\"/></text:list-style>\
</office:automatic-styles>\
<office:body><office:text>\
<text:h text:outline-level=\"1\">Annual Report</text:h>\
<text:p>Plain, <text:span text:style-name=\"T1\">bold</text:span> and <text:span text:style-name=\"T2\">italic</text:span> text with a \
<text:a xlink:href=\"https://example.com/report\">link</text:a>, a note\
<text:note text:note-class=\"footnote\"><text:note-citation>1</text:note-citation>\
<text:note-body><text:p>See the appendix.</text:p></text:note-body></text:note>.</text:p>\
<text:h text:outline-level=\"2\">Lists</text:h>\
<text:list text:style-name=\"Bul\"><text:list-item><text:p>Fruit</text:p>\
<text:list><text:list-item><text:p>Citrus</text:p>\
<text:list><text:list-item><text:p>Orange</text:p></text:list-item></text:list>\
</text:list-item></text:list></text:list-item>\
<text:list-item><text:p>Vegetables</text:p></text:list-item></text:list>\
<text:list text:style-name=\"Num\"><text:list-item><text:p>First step</text:p></text:list-item>\
<text:list-item><text:p>Second step</text:p></text:list-item></text:list>\
<text:h text:outline-level=\"2\">Figures</text:h>\
<table:table>\
<table:table-row><table:table-cell><text:p>Name</text:p></table:table-cell><table:table-cell><text:p>Qty</text:p></table:table-cell><table:table-cell><text:p>Price</text:p></table:table-cell></table:table-row>\
<table:table-row><table:table-cell><text:p>Apple</text:p></table:table-cell><table:table-cell><text:p>3</text:p></table:table-cell><table:table-cell><text:p>1.50</text:p></table:table-cell></table:table-row>\
<table:table-row><table:table-cell><text:p>Pear</text:p></table:table-cell><table:table-cell><text:p>5</text:p></table:table-cell><table:table-cell><text:p>2.25</text:p></table:table-cell></table:table-row>\
</table:table>\
<text:p><draw:frame draw:name=\"Picture 1\"><draw:image xlink:href=\"Pictures/image1.png\"/>\
<svg:desc>A tiny square</svg:desc></draw:frame></text:p>\
</office:text></office:body></office:document-content>";
    zip(
        &[
            ("mimetype", b"application/vnd.oasis.opendocument.text"),
            ("content.xml", content.as_bytes()),
            ("Pictures/image1.png", PNG),
        ],
        method,
    )
}

/// A DOCX cut off in the middle.
pub fn truncated_docx() -> Vec<u8> {
    let full = docx(CompressionMethod::Deflated);
    full[..full.len() / 2].to_vec()
}

/// A ZIP holding one entry that inflates 1000 to 1.
pub fn bomb() -> Vec<u8> {
    let big = vec![0u8; 1_000_000];
    zip(&[("word/document.xml", &big)], CompressionMethod::Deflated)
}

/// A ZIP with 5000 small entries.
pub fn many_entries() -> Vec<u8> {
    let mut w = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for i in 0..5000 {
        w.start_file(format!("f{i}.txt"), opts(CompressionMethod::Stored))
            .expect("start file");
        w.write_all(b"x").expect("write");
    }
    w.finish().expect("finish").into_inner()
}
