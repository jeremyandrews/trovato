#![allow(dead_code)] // each test file that declares this module uses part of it
//! Document fixtures built in code, for the conversion tests (B297c): a DOCX
//! with a heading, a paragraph and an image, an ODT, a PDF with no text layer,
//! and a ZIP that is none of them. No binary file is committed.

use std::io::Write;

use zip::CompressionMethod;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

/// The ODT MIME type.
pub const ODT_MIME: &str = "application/vnd.oasis.opendocument.text";

/// The DOCX MIME type.
pub const DOCX_MIME: &str =
    "application/vnd.openxmlformats-officedocument.wordprocessingml.document";

/// A 2 by 2 PNG the image decoder accepts, made with the image crate.
pub fn png() -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::RgbaImage::from_pixel(2, 2, image::Rgba([200, 30, 30, 255]))
        .write_to(&mut out, image::ImageFormat::Png)
        .expect("encode a PNG");
    out.into_inner()
}

/// Write a ZIP from `(name, method, bytes)` entries, in order.
pub fn zip(entries: &[(&str, CompressionMethod, &[u8])]) -> Vec<u8> {
    let mut w = ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, method, bytes) in entries {
        w.start_file(
            *name,
            SimpleFileOptions::default().compression_method(*method),
        )
        .expect("start file");
        w.write_all(bytes).expect("write entry");
    }
    w.finish().expect("finish zip").into_inner()
}

const W: &str = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\" \
xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\" \
xmlns:wp=\"http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing\" \
xmlns:a=\"http://schemas.openxmlformats.org/drawingml/2006/main\"";

/// A DOCX: the heading "Annual Report", a paragraph with a word in bold, and
/// one image. `word/document.xml` comes first, so the upload's content sniffer
/// reads it as the ZIP it is.
pub fn docx() -> Vec<u8> {
    let body = format!(
        "<w:document {W}><w:body>\
<w:p><w:pPr><w:pStyle w:val=\"Heading1\"/></w:pPr><w:r><w:t>Annual Report</w:t></w:r></w:p>\
<w:p><w:r><w:t xml:space=\"preserve\">Plain and </w:t></w:r><w:r><w:rPr><w:b/></w:rPr><w:t>bold</w:t></w:r></w:p>\
<w:p><w:r><w:drawing><wp:inline><wp:docPr id=\"1\" name=\"Picture 1\" descr=\"A tiny square\"/>\
<a:graphic><a:graphicData><a:blip r:embed=\"rId2\"/></a:graphicData></a:graphic></wp:inline></w:drawing></w:r></w:p>\
<w:sectPr/></w:body></w:document>"
    );
    let styles = format!(
        "<w:styles {W}>\
<w:style w:type=\"paragraph\" w:styleId=\"Heading1\"><w:name w:val=\"heading 1\"/><w:pPr><w:outlineLvl w:val=\"0\"/></w:pPr></w:style>\
</w:styles>"
    );
    let rels = "<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">\
<Relationship Id=\"rId2\" Type=\"image\" Target=\"media/image1.png\"/></Relationships>";
    let d = CompressionMethod::Deflated;
    zip(&[
        ("word/document.xml", d, body.as_bytes()),
        ("word/styles.xml", d, styles.as_bytes()),
        ("word/_rels/document.xml.rels", d, rels.as_bytes()),
        ("word/media/image1.png", CompressionMethod::Stored, &png()),
    ])
}

/// A well formed ODT: `mimetype` first and stored, then the content.
pub fn odt() -> Vec<u8> {
    let content = "<office:document-content \
xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\" \
xmlns:text=\"urn:oasis:names:tc:opendocument:xmlns:text:1.0\">\
<office:body><office:text><text:h text:outline-level=\"1\">Minutes</text:h>\
<text:p>Hello</text:p></office:text></office:body></office:document-content>";
    zip(&[
        ("mimetype", CompressionMethod::Stored, ODT_MIME.as_bytes()),
        (
            "content.xml",
            CompressionMethod::Deflated,
            content.as_bytes(),
        ),
    ])
}

/// A ZIP that someone renamed `.odt`: it holds a DOCX body, not a mimetype.
pub fn renamed_zip() -> Vec<u8> {
    zip(&[(
        "word/document.xml",
        CompressionMethod::Deflated,
        b"<w:document/>",
    )])
}

/// A ZIP whose first entry is not `mimetype`.
pub fn odt_with_mimetype_second() -> Vec<u8> {
    zip(&[
        ("content.xml", CompressionMethod::Deflated, b"<x/>"),
        ("mimetype", CompressionMethod::Stored, ODT_MIME.as_bytes()),
    ])
}

/// A ZIP whose `mimetype` entry names another type.
pub fn odt_with_wrong_mimetype() -> Vec<u8> {
    zip(&[(
        "mimetype",
        CompressionMethod::Stored,
        b"application/vnd.oasis.opendocument.spreadsheet",
    )])
}

/// A ZIP whose first entry reads `application/vnd.oasis.opendocument.text-template`:
/// the ODT type as a prefix only.
pub fn odt_with_template_mimetype() -> Vec<u8> {
    zip(&[(
        "mimetype",
        CompressionMethod::Stored,
        b"application/vnd.oasis.opendocument.text-template",
    )])
}

/// A one page PDF that draws a rectangle and no text: it needs OCR.
pub fn pdf_without_text() -> Vec<u8> {
    let content = "72 600 200 40 re f";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R >>".to_string(),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref_at = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n", objects.len() + 1).as_bytes());
    out.extend_from_slice(b"0000000000 65535 f \n");
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_at}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    out
}
