//! PDF reading: objects, pages, positioned text and images from `lopdf`,
//! handed to [`crate::pdf_layout`] for reading order and structure.
//!
//! `lopdf` parses the file; the content stream walk here is our own, so
//! every run of text carries its position and font size.

use std::collections::{BTreeMap, HashMap};

use lopdf::content::Content;
use lopdf::{Dictionary, Document, Encoding, LoadOptions, Object, ObjectId};

use crate::model::Doc;
use crate::pdf_layout::{PageData, PageImage, Run, layout};
use crate::{ConvertError, Limits, add_image};

/// Most images extracted from one document.
const MAX_IMAGES: usize = 2000;
/// Most text runs kept for one page.
const MAX_RUNS_PER_PAGE: usize = 200_000;
/// Most image placements kept for one document.
const MAX_PLACEMENTS: usize = 20_000;
/// Most nested `q` saves honoured.
const MAX_GS_DEPTH: usize = 64;

type Matrix = [f32; 6];
const IDENTITY: Matrix = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];

/// `m` then `n`.
fn mul(m: &Matrix, n: &Matrix) -> Matrix {
    [
        m[0] * n[0] + m[1] * n[2],
        m[0] * n[1] + m[1] * n[3],
        m[2] * n[0] + m[3] * n[2],
        m[2] * n[1] + m[3] * n[3],
        m[4] * n[0] + m[5] * n[2] + n[4],
        m[4] * n[1] + m[5] * n[3] + n[5],
    ]
}

fn num(o: &Object) -> Option<f32> {
    let v = o.as_float().ok()?;
    v.is_finite().then_some(v)
}

/// Exactly `N` numeric operands, or `None`.
fn nums<const N: usize>(ops: &[Object]) -> Option<[f32; N]> {
    if ops.len() != N {
        return None;
    }
    let mut out = [0.0; N];
    for (slot, o) in out.iter_mut().zip(ops) {
        *slot = num(o)?;
    }
    Some(out)
}

fn map_load_error(e: &lopdf::Error) -> ConvertError {
    use lopdf::Error as E;
    match e {
        E::Decompress(lopdf::DecompressError::MemoryLimitExceeded { .. }) => ConvertError::TooLarge,
        E::InvalidPassword | E::Decryption(_) | E::AlreadyEncrypted => {
            ConvertError::Malformed("encrypted".into())
        }
        other => ConvertError::Malformed(format!("not a readable PDF: {other}")),
    }
}

/// What the walker knows about a font.
struct FontInfo<'a> {
    encoding: Option<Encoding<'a>>,
    /// `(first char, widths in 1/1000 em)` of a simple font.
    widths: Option<(usize, Vec<f32>)>,
}

fn font_info<'a>(doc: &'a Document, dict: &'a Dictionary) -> FontInfo<'a> {
    let encoding = dict.get_font_encoding(doc).ok();
    let simple = dict
        .get(b"Subtype")
        .and_then(Object::as_name)
        .is_ok_and(|n| n != b"Type0");
    let widths = if simple {
        let first = dict
            .get(b"FirstChar")
            .and_then(Object::as_i64)
            .ok()
            .and_then(|v| usize::try_from(v).ok());
        let list = dict
            .get_deref(b"Widths", doc)
            .and_then(Object::as_array)
            .ok()
            .map(|a| a.iter().map(|o| num(o).unwrap_or(0.0)).collect::<Vec<_>>());
        first.zip(list)
    } else {
        None
    };
    FontInfo { encoding, widths }
}

impl FontInfo<'_> {
    /// Decode a shown string and estimate its advance in em.
    fn show(&self, bytes: &[u8]) -> (String, f32) {
        let text = match &self.encoding {
            Some(e) => Document::decode_text(e, bytes).unwrap_or_default(),
            None => bytes
                .iter()
                .filter(|b| b.is_ascii_graphic() || **b == b' ')
                .map(|b| *b as char)
                .collect(),
        };
        let em = match &self.widths {
            Some((first, w)) => bytes
                .iter()
                .map(|b| {
                    usize::from(*b)
                        .checked_sub(*first)
                        .and_then(|i| w.get(i))
                        .map_or(0.5, |v| *v / 1000.0)
                })
                .sum(),
            None => text.chars().count() as f32 * 0.5,
        };
        (text, em)
    }
}

/// What `q` saves and `Q` restores: the matrix and the text state.
#[derive(Clone, Copy)]
struct Saved<'a> {
    ctm: Matrix,
    size: f32,
    leading: f32,
    tc: f32,
    tw: f32,
    hscale: f32,
    font: Option<&'a FontInfo<'a>>,
}

/// The state of one text walk over a page.
struct Walker<'a> {
    ctm: Matrix,
    stack: Vec<Saved<'a>>,
    /// `q` saves past the cap, so their `Q` restores nothing.
    overflow: usize,
    tm: Matrix,
    tlm: Matrix,
    size: f32,
    leading: f32,
    tc: f32,
    tw: f32,
    hscale: f32,
    font: Option<&'a FontInfo<'a>>,
    runs: Vec<Run>,
    rotated: bool,
}

impl<'a> Walker<'a> {
    fn new() -> Self {
        Self {
            ctm: IDENTITY,
            stack: Vec::new(),
            overflow: 0,
            tm: IDENTITY,
            tlm: IDENTITY,
            size: 0.0,
            leading: 0.0,
            tc: 0.0,
            tw: 0.0,
            hscale: 1.0,
            font: None,
            runs: Vec::new(),
            rotated: false,
        }
    }

    fn translate_line(&mut self, tx: f32, ty: f32) {
        self.tlm = mul(&[1.0, 0.0, 0.0, 1.0, tx, ty], &self.tlm);
        self.tm = self.tlm;
    }

    /// Show a sequence of strings and kerning adjustments as one run.
    fn show(&mut self, parts: &[Object]) {
        let Some(font) = self.font else { return };
        let trm = mul(&self.tm, &self.ctm);
        let scale_x = trm[0].hypot(trm[1]);
        let size = self.size * trm[2].hypot(trm[3]);
        let origin = (trm[4], trm[5]);
        let mut text = String::new();
        let mut advance = 0.0f32;
        for p in parts {
            match p {
                Object::String(bytes, _) => {
                    let (t, em) = font.show(bytes);
                    let chars = t.chars().count() as f32;
                    let spaces = t.chars().filter(|c| *c == ' ').count() as f32;
                    text.push_str(&t);
                    advance += (em * self.size + self.tc * chars + self.tw * spaces) * self.hscale;
                }
                other => {
                    if let Some(n) = num(other) {
                        advance -= n / 1000.0 * self.size * self.hscale;
                        if n <= -180.0 && !text.ends_with(' ') && !text.is_empty() {
                            text.push(' ');
                        }
                    }
                }
            }
        }
        // Advance the text matrix whatever happens to the run.
        let moved = mul(&[1.0, 0.0, 0.0, 1.0, advance, 0.0], &self.tm);
        self.tm = moved;
        if text.trim().is_empty() || !size.is_finite() || size <= 0.0 {
            return;
        }
        if trm[1].abs() > 0.01 * trm[0].abs().max(0.001) || trm[0] < 0.0 {
            self.rotated = true;
            return;
        }
        if self.runs.len() >= MAX_RUNS_PER_PAGE {
            return;
        }
        let w = (advance * scale_x).abs();
        if origin.0.is_finite() && origin.1.is_finite() && w.is_finite() {
            self.runs.push(Run {
                x: origin.0,
                y: origin.1,
                w,
                size,
                text,
            });
        }
    }
}

/// Convert a PDF to the document model.
pub(crate) fn read(bytes: &[u8], limits: &Limits) -> Result<(Doc, u32), ConvertError> {
    let opts = LoadOptions {
        max_decompressed_size: Some(
            usize::try_from(limits.max_uncompressed_bytes).unwrap_or(usize::MAX),
        ),
        ..LoadOptions::default()
    };
    let pdf = Document::load_mem_with_options(bytes, opts).map_err(|e| map_load_error(&e))?;
    if pdf.is_encrypted() {
        return Err(ConvertError::Malformed("encrypted".into()));
    }
    let max = limits.max_pages as usize;
    let page_ids: Vec<ObjectId> = pdf.page_iter().take(max.saturating_add(1)).collect();
    if page_ids.len() > max {
        return Err(ConvertError::TooManyPages(limits.max_pages));
    }
    if page_ids.is_empty() {
        return Err(ConvertError::Malformed("the PDF has no pages".into()));
    }
    let page_count = page_ids.len() as u32;

    let mut doc = Doc::default();
    let mut budget = limits.max_uncompressed_bytes;
    let mut pages: Vec<PageData> = Vec::new();
    let mut total_chars = 0usize;
    let mut warnings: Vec<String> = Vec::new();
    let mut images = Vec::new();
    let mut index = crate::ImageIndex::default();
    let mut by_object: HashMap<ObjectId, Option<String>> = HashMap::new();
    let mut any_image = false;
    let mut placements = 0usize;

    for (n, id) in page_ids.iter().enumerate() {
        let number = n as u32 + 1;
        let remaining = usize::try_from(budget).unwrap_or(usize::MAX);
        let content = match pdf.get_page_content_with_limit(*id, remaining) {
            Ok(c) => c,
            Err(lopdf::Error::Decompress(lopdf::DecompressError::MemoryLimitExceeded {
                ..
            })) => {
                return Err(ConvertError::TooLarge);
            }
            Err(_) => {
                warnings.push(format!("page {number}: the page content could not be read"));
                pages.push(PageData {
                    number,
                    ..PageData::default()
                });
                continue;
            }
        };
        budget = budget.saturating_sub(content.len() as u64);

        // Fonts and XObjects by resource name.
        let font_dicts: BTreeMap<Vec<u8>, &Dictionary> =
            pdf.get_page_fonts(*id).unwrap_or_default();
        let fonts: HashMap<Vec<u8>, FontInfo<'_>> = font_dicts
            .into_iter()
            .map(|(k, d)| (k, font_info(&pdf, d)))
            .collect();
        let xobjects = page_xobjects(&pdf, *id);

        let mut w = Walker::new();
        let (bottom, height) = media_box(&pdf, *id);
        let mut page = PageData {
            number,
            bottom,
            height,
            ..PageData::default()
        };
        let mut form_skipped = false;
        let mut image_k = 0usize;
        let mut ops = 0usize;
        for op in Content::decode_iter(&content) {
            let Ok(op) = op else {
                warnings.push(format!(
                    "page {number}: the content stream is damaged after this point"
                ));
                break;
            };
            ops += 1;
            if ops > 5_000_000 {
                warnings.push(format!(
                    "page {number}: the content stream was cut at 5000000 operations"
                ));
                break;
            }
            let a = &op.operands;
            match op.operator.as_str() {
                "q" => {
                    if w.stack.len() < MAX_GS_DEPTH {
                        w.stack.push(Saved {
                            ctm: w.ctm,
                            size: w.size,
                            leading: w.leading,
                            tc: w.tc,
                            tw: w.tw,
                            hscale: w.hscale,
                            font: w.font,
                        });
                    } else {
                        w.overflow += 1;
                    }
                }
                "Q" if w.overflow > 0 => w.overflow -= 1,
                "Q" => {
                    if let Some(s) = w.stack.pop() {
                        w.ctm = s.ctm;
                        w.size = s.size;
                        w.leading = s.leading;
                        w.tc = s.tc;
                        w.tw = s.tw;
                        w.hscale = s.hscale;
                        w.font = s.font;
                    }
                }
                "cm" => {
                    if let Some(v) = nums::<6>(a) {
                        w.ctm = mul(&v, &w.ctm);
                    }
                }
                "BT" => {
                    w.tm = IDENTITY;
                    w.tlm = IDENTITY;
                }
                "Tf" => {
                    if let (Some(Object::Name(name)), Some(sz)) =
                        (a.first(), a.get(1).and_then(num))
                    {
                        w.font = fonts.get(name);
                        w.size = sz;
                    }
                }
                "TL" => w.leading = a.first().and_then(num).unwrap_or(w.leading),
                "Tc" => w.tc = a.first().and_then(num).unwrap_or(w.tc),
                "Tw" => w.tw = a.first().and_then(num).unwrap_or(w.tw),
                "Tz" => w.hscale = a.first().and_then(num).map_or(w.hscale, |v| v / 100.0),
                "Td" | "TD" => {
                    if let Some(v) = nums::<2>(a) {
                        if op.operator == "TD" {
                            w.leading = -v[1];
                        }
                        w.translate_line(v[0], v[1]);
                    }
                }
                "Tm" => {
                    if let Some(v) = nums::<6>(a) {
                        w.tm = v;
                        w.tlm = w.tm;
                    }
                }
                "T*" => w.translate_line(0.0, -w.leading),
                "Tj" => w.show(a),
                "TJ" => {
                    if let Some(Object::Array(parts)) = a.first() {
                        w.show(parts);
                    }
                }
                "'" => {
                    w.translate_line(0.0, -w.leading);
                    w.show(a);
                }
                "\"" => {
                    if let (Some(aw), Some(ac)) = (a.first().and_then(num), a.get(1).and_then(num))
                    {
                        w.tw = aw;
                        w.tc = ac;
                    }
                    w.translate_line(0.0, -w.leading);
                    w.show(a.get(2..).unwrap_or_default());
                }
                "BI" | "ID" => any_image = true,
                "Do" => {
                    let Some(Object::Name(name)) = a.first() else {
                        continue;
                    };
                    let Some(oid) = xobjects.get(name) else {
                        continue;
                    };
                    let Ok(stream) = pdf.get_object(*oid).and_then(Object::as_stream) else {
                        continue;
                    };
                    match stream.dict.get(b"Subtype").and_then(Object::as_name) {
                        Ok(b"Image") => {
                            any_image = true;
                            let cached = by_object.get(oid).cloned();
                            let name = match cached {
                                Some(n) => n,
                                None => {
                                    image_k += 1;
                                    let n = if images.len() >= MAX_IMAGES {
                                        warnings.push(format!(
                                            "page {number}: more than {MAX_IMAGES} images, the rest were skipped"
                                        ));
                                        None
                                    } else {
                                        extract_image(
                                            stream,
                                            number,
                                            image_k,
                                            &pdf,
                                            &mut budget,
                                            &mut images,
                                            &mut index,
                                            &mut warnings,
                                        )
                                    };
                                    by_object.insert(*oid, n.clone());
                                    n
                                }
                            };
                            if name.is_some() && placements >= MAX_PLACEMENTS {
                                if placements == MAX_PLACEMENTS {
                                    placements += 1;
                                    warnings.push(format!(
                                        "page {number}: more than {MAX_PLACEMENTS} image placements, the rest were skipped"
                                    ));
                                }
                            } else if let Some(name) = name {
                                placements += 1;
                                let c = w.ctm;
                                let xs = [c[4], c[4] + c[0], c[4] + c[2], c[4] + c[0] + c[2]];
                                let ys = [c[5], c[5] + c[1], c[5] + c[3], c[5] + c[1] + c[3]];
                                let x0 = xs.iter().copied().fold(f32::INFINITY, f32::min);
                                let x1 = xs.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                                let y_top = ys.iter().copied().fold(f32::NEG_INFINITY, f32::max);
                                if x0.is_finite() && x1.is_finite() && y_top.is_finite() {
                                    page.images.push(PageImage {
                                        name,
                                        x0,
                                        x1,
                                        y_top,
                                    });
                                }
                            }
                        }
                        Ok(b"Form") => {
                            // A scan is often wrapped in a form, so it counts for OCR.
                            any_image = true;
                            if !form_skipped {
                                form_skipped = true;
                                warnings.push(format!(
                                    "page {number}: text inside a form object was skipped"
                                ));
                            }
                        }
                        _ => {}
                    }
                }
                _ => {}
            }
        }
        if w.rotated {
            warnings.push(format!(
                "page {number}: rotated or mirrored text was skipped"
            ));
        }
        if w.runs.len() >= MAX_RUNS_PER_PAGE {
            warnings.push(format!(
                "page {number}: text was cut at {MAX_RUNS_PER_PAGE} runs"
            ));
        }
        total_chars += w
            .runs
            .iter()
            .map(|r| r.text.chars().filter(|c| !c.is_whitespace()).count())
            .sum::<usize>();
        page.runs = w.runs;
        pages.push(page);
    }

    // No text layer at all (scans, outlined lettering, text kept in forms)
    // is never an empty success.
    if total_chars == 0 || (any_image && total_chars < 20 * page_ids.len()) {
        return Err(ConvertError::NeedsOcr);
    }
    layout(&pages, &mut doc);
    doc.images = images;
    for w in warnings {
        doc.warn(&w);
    }
    Ok((doc, page_count))
}

/// `(bottom, height)` of a page's media box, inherited from its parents.
fn media_box(pdf: &Document, page: ObjectId) -> (f32, f32) {
    let mut id = page;
    for _ in 0..16 {
        let Ok(d) = pdf.get_dictionary(id) else { break };
        if let Ok(Object::Array(a)) = d.get_deref(b"MediaBox", pdf)
            && a.len() == 4
            && let (Some(y0), Some(y1)) = (a.get(1).and_then(num), a.get(3).and_then(num))
        {
            let (lo, hi) = (y0.min(y1), y0.max(y1));
            if hi - lo > 1.0 {
                return (lo, hi - lo);
            }
            break;
        }
        match d.get(b"Parent").and_then(Object::as_reference) {
            Ok(p) => id = p,
            Err(_) => break,
        }
    }
    (0.0, 792.0)
}

/// The image and form XObjects a page's resources name.
fn page_xobjects(pdf: &Document, page: ObjectId) -> BTreeMap<Vec<u8>, ObjectId> {
    let mut out = BTreeMap::new();
    let Ok((direct, ids)) = pdf.get_page_resources(page) else {
        return out;
    };
    let mut dicts: Vec<&Dictionary> = direct.into_iter().collect();
    dicts.extend(ids.iter().filter_map(|i| pdf.get_dictionary(*i).ok()));
    for res in dicts {
        let xo = match res.get(b"XObject") {
            Ok(Object::Dictionary(d)) => Some(d),
            Ok(Object::Reference(r)) => pdf.get_dictionary(*r).ok(),
            _ => None,
        };
        if let Some(xo) = xo {
            for (k, v) in xo.iter() {
                if let Object::Reference(r) = v {
                    out.entry(k.clone()).or_insert(*r);
                }
            }
        }
    }
    out
}

/// Channels of a colour space, when the image can be re-encoded as PNG.
fn channels(pdf: &Document, cs: &Object, depth: u8) -> Option<u8> {
    // A colour space that names itself would otherwise recurse forever.
    if depth > 4 {
        return None;
    }
    match cs {
        Object::Name(n) => match n.as_slice() {
            b"DeviceGray" | b"CalGray" | b"G" => Some(1),
            b"DeviceRGB" | b"CalRGB" | b"RGB" => Some(3),
            _ => None,
        },
        Object::Array(a) => match a.first()? {
            Object::Name(n) if n == b"ICCBased" => {
                let id = a.get(1)?.as_reference().ok()?;
                let n = pdf
                    .get_object(id)
                    .ok()?
                    .as_stream()
                    .ok()?
                    .dict
                    .get(b"N")
                    .ok()?
                    .as_i64()
                    .ok()?;
                u8::try_from(n).ok().filter(|n| matches!(n, 1 | 3))
            }
            first => channels(pdf, first, depth + 1),
        },
        Object::Reference(r) => channels(pdf, pdf.get_object(*r).ok()?, depth + 1),
        _ => None,
    }
}

/// Take one image XObject out of the PDF: a JPEG as it is, raw or Flate
/// samples re-encoded as PNG. Anything else is skipped with a warning.
#[allow(clippy::too_many_arguments)] // one call site; a struct would only rename the arguments
fn extract_image(
    stream: &lopdf::Stream,
    page: u32,
    k: usize,
    pdf: &Document,
    budget: &mut u64,
    images: &mut Vec<crate::ExtractedImage>,
    index: &mut crate::ImageIndex,
    warnings: &mut Vec<String>,
) -> Option<String> {
    let mut skip = |why: &str| {
        warnings.push(format!("page {page}: an image was skipped ({why})"));
        None
    };
    let filters: Vec<Vec<u8>> = stream
        .filters()
        .map(|f| f.into_iter().map(<[u8]>::to_vec).collect())
        .unwrap_or_default();
    if filters.len() == 1 && filters[0] == b"DCTDecode" {
        let len = stream.content.len() as u64;
        if len > *budget {
            return skip("too large");
        }
        *budget -= len;
        return Some(add_image(
            images,
            index,
            &format!("page{page}-image{k}.jpg"),
            stream.content.clone(),
        ));
    }
    if !(filters.is_empty() || (filters.len() == 1 && filters[0] == b"FlateDecode")) {
        return skip("unsupported encoding");
    }
    let dim = |key: &[u8]| {
        stream
            .dict
            .get(key)
            .and_then(Object::as_i64)
            .ok()
            .and_then(|v| u32::try_from(v).ok())
            .filter(|v| (1..=30_000).contains(v))
    };
    let (Some(w), Some(h)) = (dim(b"Width"), dim(b"Height")) else {
        return skip("bad size");
    };
    let bpc = stream
        .dict
        .get(b"BitsPerComponent")
        .and_then(Object::as_i64)
        .ok()
        .and_then(|v| u8::try_from(v).ok())
        .unwrap_or(8);
    let ch = stream
        .dict
        .get(b"ColorSpace")
        .ok()
        .and_then(|cs| channels(pdf, cs, 0));
    let (Some(ch), true) = (
        ch,
        matches!((ch, bpc), (Some(1), 1 | 2 | 4 | 8 | 16) | (Some(3), 8 | 16)),
    ) else {
        return skip("colour space not supported");
    };
    let row = (u64::from(w) * u64::from(ch) * u64::from(bpc)).div_ceil(8);
    let need = row * u64::from(h);
    if need > *budget {
        return skip("too large");
    }
    let parms = stream.dict.get(b"DecodeParms").ok().and_then(|p| match p {
        Object::Dictionary(d) => Some(d),
        Object::Array(a) => a.first().and_then(|o| o.as_dict().ok()),
        _ => None,
    });
    let parm = |key: &[u8], default: i64| {
        parms
            .and_then(|d| d.get(key).ok())
            .and_then(|o| o.as_i64().ok())
            .unwrap_or(default)
    };
    let predictor = if filters.is_empty() {
        1
    } else {
        parm(b"Predictor", 1)
    };
    // Row predictors put one filter byte before each row in the inflated data.
    let inflated = if predictor >= 10 {
        need + u64::from(h)
    } else {
        need
    };
    if inflated > *budget {
        return skip("too large");
    }
    let data = if filters.is_empty() {
        stream.content.clone()
    } else {
        match stream
            .decompressed_content_with_limit(usize::try_from(inflated).unwrap_or(usize::MAX))
        {
            Ok(d) => d,
            Err(_) => return skip("damaged data"),
        }
    };
    if (data.len() as u64) < need {
        return skip("damaged data");
    }
    let mut png_bytes = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut png_bytes, w, h);
        enc.set_color(if ch == 1 {
            png::ColorType::Grayscale
        } else {
            png::ColorType::Rgb
        });
        enc.set_depth(match bpc {
            1 => png::BitDepth::One,
            2 => png::BitDepth::Two,
            4 => png::BitDepth::Four,
            16 => png::BitDepth::Sixteen,
            _ => png::BitDepth::Eight,
        });
        let ok = enc
            .write_header()
            .and_then(|mut wr| wr.write_image_data(&data[..usize::try_from(need).unwrap_or(0)]))
            .is_ok();
        if !ok {
            return skip("could not be encoded");
        }
    }
    if stream.dict.has(b"SMask") || stream.dict.has(b"Mask") {
        warnings.push(format!(
            "page {page}: an image has transparency, which was dropped"
        ));
    }
    *budget = budget.saturating_sub(need);
    Some(add_image(
        images,
        index,
        &format!("page{page}-image{k}.png"),
        png_bytes,
    ))
}
