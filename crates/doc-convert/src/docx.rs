//! DOCX: `word/document.xml` with its styles, numbering, relationships and
//! footnotes.

use std::collections::HashMap;

use crate::model::{Block, Doc, Inline, escape, escape_url, safe_url};
use crate::xml::{Ev, events};
use crate::zipread::Archive;
use crate::{ConvertError, ImageIndex, Limits, add_image};

#[derive(Default)]
struct Style {
    name: String,
    outline: Option<u8>,
    based_on: Option<String>,
    num: Option<(String, usize)>,
}

#[derive(Default)]
struct Numbering {
    /// numId to abstractNumId.
    nums: HashMap<String, String>,
    /// (abstractNumId, ilvl) to "is ordered".
    levels: HashMap<(String, usize), bool>,
}

fn parse_styles(bytes: &[u8]) -> Result<HashMap<String, Style>, ConvertError> {
    let mut out = HashMap::new();
    let mut cur: Option<(String, Style)> = None;
    for ev in events(bytes, "word/styles.xml")? {
        match &ev {
            Ev::Start { name, .. } => match name.as_str() {
                "style" => {
                    let id = ev.attr("styleId").unwrap_or_default().to_string();
                    cur = Some((id, Style::default()));
                }
                "name" => {
                    if let Some((_, s)) = cur.as_mut() {
                        s.name = ev.attr("val").unwrap_or_default().to_string();
                    }
                }
                "basedOn" => {
                    if let Some((_, s)) = cur.as_mut() {
                        s.based_on = ev.attr("val").map(str::to_string);
                    }
                }
                "outlineLvl" => {
                    if let Some((_, s)) = cur.as_mut() {
                        s.outline = ev
                            .attr("val")
                            .and_then(|v| v.parse::<u8>().ok())
                            .filter(|l| *l < 9);
                    }
                }
                "numId" => {
                    if let Some((_, s)) = cur.as_mut() {
                        let id = ev.attr("val").unwrap_or_default().to_string();
                        let lvl = s.num.as_ref().map_or(0, |n| n.1);
                        s.num = Some((id, lvl));
                    }
                }
                "ilvl" => {
                    if let Some((_, s)) = cur.as_mut() {
                        let lvl = ev.attr("val").and_then(|v| v.parse().ok()).unwrap_or(0);
                        let id = s.num.take().map(|n| n.0).unwrap_or_default();
                        s.num = Some((id, lvl));
                    }
                }
                _ => {}
            },
            Ev::End(n) if n == "style" => {
                if let Some((id, s)) = cur.take() {
                    out.insert(id, s);
                }
            }
            _ => {}
        }
    }
    Ok(out)
}

fn parse_numbering(bytes: &[u8]) -> Result<Numbering, ConvertError> {
    let mut n = Numbering::default();
    let mut abstract_id = String::new();
    let mut ilvl = 0usize;
    let mut num_id: Option<String> = None;
    for ev in events(bytes, "word/numbering.xml")? {
        match &ev {
            Ev::Start { name, .. } => match name.as_str() {
                "abstractNum" => {
                    abstract_id = ev.attr("abstractNumId").unwrap_or_default().to_string();
                }
                "lvl" => ilvl = ev.attr("ilvl").and_then(|v| v.parse().ok()).unwrap_or(0),
                "numFmt" => {
                    let ordered = ev.attr("val").is_some_and(|v| v != "bullet" && v != "none");
                    n.levels.insert((abstract_id.clone(), ilvl), ordered);
                }
                "num" => num_id = ev.attr("numId").map(str::to_string),
                "abstractNumId" => {
                    if let (Some(id), Some(a)) = (num_id.as_ref(), ev.attr("val")) {
                        n.nums.insert(id.clone(), a.to_string());
                    }
                }
                _ => {}
            },
            Ev::End(name) if name == "num" => num_id = None,
            _ => {}
        }
    }
    Ok(n)
}

/// Relationship id to (target, external).
fn parse_rels(bytes: &[u8], part: &str) -> Result<Rels, ConvertError> {
    let mut out = HashMap::new();
    for ev in events(bytes, part)? {
        if let Ev::Start { name, .. } = &ev
            && name == "Relationship"
            && let (Some(id), Some(target)) = (ev.attr("Id"), ev.attr("Target"))
        {
            let external = ev.attr("TargetMode") == Some("External");
            out.insert(id.to_string(), (target.to_string(), external));
        }
    }
    Ok(out)
}

/// A part's relationships: id to (target, is external).
type Rels = HashMap<String, (String, bool)>;

struct Env {
    styles: HashMap<String, Style>,
    numbering: Numbering,
    /// Footnote id to its text.
    notes: HashMap<String, String>,
}

impl Env {
    /// Heading level and list membership of a style, following `basedOn`.
    fn resolve(&self, style: Option<&str>) -> (Option<u8>, Option<(String, usize)>) {
        let mut level = None;
        let mut num = None;
        let mut cur = style;
        for _ in 0..16 {
            let Some(s) = cur.and_then(|id| self.styles.get(id)) else {
                break;
            };
            if level.is_none() {
                let lname = s.name.to_ascii_lowercase();
                level = s.outline.map(|o| o.saturating_add(1)).or_else(|| {
                    if lname == "title" {
                        Some(1)
                    } else {
                        lname
                            .strip_prefix("heading ")
                            .and_then(|n| n.trim().parse::<u8>().ok())
                    }
                });
            }
            if num.is_none() {
                num = s.num.clone();
            }
            cur = s.based_on.as_deref();
        }
        (level.map(|l| l.clamp(1, 6)), num)
    }
}

#[derive(Default)]
struct Para {
    style: Option<String>,
    outline: Option<u8>,
    num_id: Option<String>,
    ilvl: usize,
    /// The inline being built; hyperlinks push a nested one.
    stack: Vec<(Inline, Option<String>)>,
}

#[derive(Default)]
struct Table {
    depth: usize,
    rows: Vec<Vec<String>>,
    row: Vec<String>,
    cell: Vec<String>,
    in_cell: bool,
    span: usize,
}

struct Walker<'e, 'a> {
    env: &'e Env,
    /// Relationships of the part being read.
    rels: &'e Rels,
    ar: &'e mut Archive<'a>,
    doc: Doc,
    seen_images: ImageIndex,
    /// An archive limit hit while reading an image; it fails the conversion.
    fatal: Option<ConvertError>,
    /// Footnote id and body, collected when reading `footnotes.xml`.
    note_defs: Vec<(String, String)>,
    /// Footnote paragraphs when reading `footnotes.xml`.
    note_paras: Option<Vec<String>>,
    para: Option<Para>,
    table: Table,
    alt: String,
    /// Paragraphs interrupted by a nested one (a text box).
    saved: Vec<Para>,
    /// Footnote id to its number, so a note cited twice is stored once.
    note_nums: HashMap<String, usize>,
}

impl Walker<'_, '_> {
    fn finish_para(&mut self) {
        if let Some(p) = self.para.take() {
            self.finish_one(p);
        }
        // Resume the paragraph a nested one interrupted.
        self.para = self.saved.pop();
    }

    fn finish_one(&mut self, mut p: Para) {
        while p.stack.len() > 1 {
            if let Some((inl, _)) = p.stack.pop()
                && let Some((parent, _)) = p.stack.last_mut()
            {
                parent.raw(&inl.finish());
            }
        }
        let Some((inline, _)) = p.stack.pop() else {
            return;
        };
        if inline.is_empty() {
            return;
        }
        let text = inline.finish();
        if self.table.depth > 0 && self.table.in_cell {
            self.table.cell.push(text);
            return;
        }
        if let Some(notes) = self.note_paras.as_mut() {
            notes.push(text);
            return;
        }
        let (style_level, style_num) = self.env.resolve(p.style.as_deref());
        if let Some(level) = p
            .outline
            .map(|o| o.saturating_add(1).clamp(1, 6))
            .or(style_level)
        {
            self.doc.blocks.push(Block::Heading(level, text));
            return;
        }
        let num = match (p.num_id, style_num) {
            (Some(id), _) => Some((id, p.ilvl)),
            (None, Some((id, lvl))) => Some((id, lvl)),
            _ => None,
        };
        match num {
            Some((id, ilvl)) if id != "0" => {
                let ordered = self
                    .env
                    .numbering
                    .nums
                    .get(&id)
                    .and_then(|a| self.env.numbering.levels.get(&(a.clone(), ilvl)))
                    .copied()
                    .unwrap_or(false);
                self.doc.blocks.push(Block::Item {
                    depth: ilvl.min(8),
                    ordered,
                    text,
                });
            }
            _ => self.doc.blocks.push(Block::Para(text)),
        }
    }

    fn image(&mut self, rid: &str) {
        let Some((target, external)) = self.rels.get(rid) else {
            self.doc.warn("an image refers to a missing relationship");
            return;
        };
        if *external {
            self.doc.warn("a linked (not embedded) image was dropped");
            return;
        }
        let path = match target.strip_prefix('/') {
            Some(t) => t.to_string(),
            None => format!("word/{target}"),
        };
        if path.contains("..") {
            self.doc.warn("an image with an unsafe path was dropped");
            return;
        }
        // An image used twice is read and stored once; `add_image` finds the
        // known name by its path and ignores the bytes.
        if self.fatal.is_some() || self.seen_images.has_failed(&path) {
            return;
        }
        let read = match self.seen_images.name_of(&path) {
            Some(name) => Ok(Some(name.to_string())),
            None => self.ar.read(&path).map(|o| {
                o.map(|bytes| add_image(&mut self.doc.images, &mut self.seen_images, &path, bytes))
            }),
        };
        match read {
            Ok(Some(name)) => {
                let alt = escape(self.alt.trim());
                if let Some(p) = self.para.as_mut()
                    && let Some((inl, _)) = p.stack.last_mut()
                {
                    inl.raw(&format!("![{alt}]({})", escape_url(&name)));
                }
            }
            Ok(None) => self
                .doc
                .warn("an embedded image is missing from the archive"),
            Err(ConvertError::ZipBomb) => self.fatal = Some(ConvertError::ZipBomb),
            Err(_) => {
                self.seen_images.mark_failed(&path);
                self.doc.warn("an embedded image could not be read");
            }
        }
    }

    fn run(&mut self, evs: &[Ev], is_main: bool) {
        let mut in_ppr = false;
        let mut in_rpr = false;
        let mut in_run = false;
        let mut in_t = false;
        let mut bold = false;
        let mut italic = false;
        let mut fallback = 0usize;
        let mut note_id: Option<String> = None;
        for ev in evs {
            if fallback > 0 {
                match ev {
                    Ev::Start { .. } => fallback += 1,
                    Ev::End(_) => fallback -= 1,
                    Ev::Text(_) => {}
                }
                continue;
            }
            match ev {
                Ev::Start { name, .. } => match name.as_str() {
                    "Fallback" => fallback = 1,
                    "footnote" if !is_main => {
                        let skip = ev.attr("type").is_some_and(|t| t != "normal");
                        note_id = (!skip).then(|| ev.attr("id").unwrap_or_default().to_string());
                        self.note_paras = Some(Vec::new());
                    }
                    "tbl" => {
                        self.table.depth += 1;
                        if self.table.depth > 1 {
                            self.doc
                                .warn("a nested table was flattened into its parent cell");
                        } else {
                            self.table = Table {
                                depth: 1,
                                ..Table::default()
                            };
                        }
                    }
                    "tr" if self.table.depth == 1 => self.table.row = Vec::new(),
                    "tc" if self.table.depth == 1 => {
                        self.table.cell = Vec::new();
                        self.table.in_cell = true;
                        self.table.span = 1;
                    }
                    "gridSpan" if self.table.depth == 1 && self.table.in_cell => {
                        let n = ev.attr("val").and_then(|v| v.parse::<usize>().ok());
                        self.table.span = n.unwrap_or(1).clamp(1, 64);
                        if self.table.span > 1 {
                            self.doc
                                .warn("merged table cells were flattened into separate cells");
                        }
                    }
                    "vMerge" | "hMerge" if self.table.depth == 1 => {
                        self.doc
                            .warn("merged table cells were flattened into separate cells");
                    }
                    "p" => {
                        if let Some(outer) = self.para.take() {
                            self.saved.push(outer);
                        }
                        self.para = Some(Para {
                            stack: vec![(Inline::default(), None)],
                            ..Para::default()
                        });
                    }
                    "pPr" => in_ppr = true,
                    "rPr" => in_rpr = true,
                    "pStyle" if in_ppr => {
                        if let Some(p) = self.para.as_mut() {
                            p.style = ev.attr("val").map(str::to_string);
                        }
                    }
                    "outlineLvl" if in_ppr => {
                        if let Some(p) = self.para.as_mut() {
                            p.outline = ev
                                .attr("val")
                                .and_then(|v| v.parse::<u8>().ok())
                                .filter(|l| *l < 9);
                        }
                    }
                    "numId" if in_ppr => {
                        if let Some(p) = self.para.as_mut() {
                            p.num_id = ev.attr("val").map(str::to_string);
                        }
                    }
                    "ilvl" if in_ppr => {
                        if let Some(p) = self.para.as_mut() {
                            p.ilvl = ev.attr("val").and_then(|v| v.parse().ok()).unwrap_or(0);
                        }
                    }
                    "r" => {
                        in_run = true;
                        bold = false;
                        italic = false;
                    }
                    "b" if in_run && in_rpr => bold = on(ev),
                    "i" if in_run && in_rpr => italic = on(ev),
                    "t" if in_run => in_t = true,
                    "tab" if in_run && !in_ppr => self.add_text(" ", false, false),
                    "br" | "cr" if in_run => {
                        if ev.attr("type") != Some("page") {
                            self.add_raw("  \n");
                        }
                    }
                    "hyperlink" => {
                        let url = ev
                            .attr("id")
                            .and_then(|id| self.rels.get(id))
                            .filter(|(_, ext)| *ext)
                            .map(|(t, _)| t.clone())
                            .filter(|t| safe_url(t));
                        if let Some(p) = self.para.as_mut() {
                            p.stack.push((Inline::default(), url));
                        }
                    }
                    "docPr" => {
                        self.alt = ev
                            .attr("descr")
                            .filter(|d| !d.is_empty())
                            .or_else(|| ev.attr("name"))
                            .unwrap_or_default()
                            .to_string();
                    }
                    "blip" => {
                        if let Some(id) = ev.attr("embed") {
                            self.image(id);
                        } else if ev.attr("link").is_some() {
                            self.doc.warn("a linked (not embedded) image was dropped");
                        }
                    }
                    "imagedata" => {
                        if let Some(id) = ev.attr("id") {
                            self.image(id);
                        }
                    }
                    "footnoteReference" if is_main => {
                        let id = ev.attr("id").unwrap_or_default();
                        match self.env.notes.get(id) {
                            Some(body) => {
                                let n = match self.note_nums.get(id) {
                                    Some(n) => *n,
                                    None => {
                                        self.doc.footnotes.push(body.clone());
                                        let n = self.doc.footnotes.len();
                                        self.note_nums.insert(id.to_string(), n);
                                        n
                                    }
                                };
                                self.add_raw(&format!("[^{n}]"));
                            }
                            None => self.doc.warn("a footnote reference has no footnote"),
                        }
                    }
                    _ => {}
                },
                Ev::End(name) => match name.as_str() {
                    "pPr" => in_ppr = false,
                    "rPr" => in_rpr = false,
                    "r" => in_run = false,
                    "t" => in_t = false,
                    "p" => self.finish_para(),
                    "hyperlink" => {
                        if let Some(p) = self.para.as_mut()
                            && p.stack.len() > 1
                            && let Some((inl, url)) = p.stack.pop()
                            && let Some((parent, _)) = p.stack.last_mut()
                        {
                            let empty = inl.is_empty();
                            let text = inl.finish();
                            match url {
                                Some(u) if !empty => {
                                    parent.raw(&format!("[{text}]({})", escape_url(&u)));
                                }
                                _ => parent.raw(&text),
                            }
                        }
                    }
                    "tc" if self.table.depth == 1 => {
                        let text = self.table.cell.join("<br>");
                        self.table.row.push(text);
                        for _ in 1..self.table.span {
                            self.table.row.push(String::new());
                        }
                        self.table.in_cell = false;
                    }
                    "tr" if self.table.depth == 1 => {
                        let row = std::mem::take(&mut self.table.row);
                        self.table.rows.push(row);
                    }
                    "tbl" if self.table.depth > 0 => {
                        self.table.depth -= 1;
                        if self.table.depth == 0 {
                            let rows = std::mem::take(&mut self.table.rows);
                            if !rows.is_empty() {
                                self.doc.blocks.push(Block::Table(rows));
                            }
                        }
                    }
                    "footnote" if !is_main => {
                        let paras = self.note_paras.take().unwrap_or_default();
                        if let Some(id) = note_id.take() {
                            self.note_defs.push((id, paras.join(" ")));
                        }
                    }
                    _ => {}
                },
                Ev::Text(t) => {
                    if in_t {
                        self.add_text(t, bold, italic);
                    }
                }
            }
        }
        // A part that ends inside a paragraph still yields its text.
        while self.para.is_some() {
            self.finish_para();
        }
    }

    fn add_text(&mut self, text: &str, bold: bool, italic: bool) {
        if let Some(p) = self.para.as_mut()
            && let Some((inl, _)) = p.stack.last_mut()
        {
            inl.run(text, bold, italic);
        }
    }

    fn add_raw(&mut self, md: &str) {
        if let Some(p) = self.para.as_mut()
            && let Some((inl, _)) = p.stack.last_mut()
        {
            inl.raw(md);
        }
    }
}

/// A toggle property such as `<w:b/>` is on unless `w:val` turns it off.
fn on(ev: &Ev) -> bool {
    !matches!(ev.attr("val"), Some("0" | "false" | "off" | "none"))
}

/// Convert a DOCX file to the intermediate model.
pub(crate) fn read(bytes: &[u8], limits: &Limits) -> Result<Doc, ConvertError> {
    let mut ar = Archive::open(bytes, limits)?;
    let body = ar
        .read("word/document.xml")?
        .ok_or_else(|| ConvertError::Malformed("missing word/document.xml".into()))?;
    let styles = match ar.read("word/styles.xml")? {
        Some(b) => parse_styles(&b)?,
        None => HashMap::new(),
    };
    let numbering = match ar.read("word/numbering.xml")? {
        Some(b) => parse_numbering(&b)?,
        None => Numbering::default(),
    };
    let rels = match ar.read("word/_rels/document.xml.rels")? {
        Some(b) => parse_rels(&b, "word/_rels/document.xml.rels")?,
        None => HashMap::new(),
    };
    let note_xml = ar.read("word/footnotes.xml")?;
    let mut env = Env {
        styles,
        numbering,
        notes: HashMap::new(),
    };
    // Images and warnings found in the footnotes carry into the document.
    let mut doc = Doc::default();
    let mut seen_images = ImageIndex::default();
    if let Some(b) = note_xml {
        let note_rels = match ar.read("word/_rels/footnotes.xml.rels")? {
            Some(r) => parse_rels(&r, "word/_rels/footnotes.xml.rels")?,
            None => HashMap::new(),
        };
        let evs = events(&b, "word/footnotes.xml")?;
        let mut w = Walker {
            env: &env,
            rels: &note_rels,
            ar: &mut ar,
            doc,
            seen_images,
            fatal: None,
            note_defs: Vec::new(),
            note_paras: None,
            para: None,
            table: Table::default(),
            alt: String::new(),
            saved: Vec::new(),
            note_nums: HashMap::new(),
        };
        w.run(&evs, false);
        if let Some(e) = w.fatal {
            return Err(e);
        }
        let defs = std::mem::take(&mut w.note_defs);
        doc = w.doc;
        seen_images = w.seen_images;
        for (id, text) in defs {
            env.notes.insert(id, text);
        }
    }
    let evs = events(&body, "word/document.xml")?;
    let mut w = Walker {
        env: &env,
        rels: &rels,
        ar: &mut ar,
        doc,
        seen_images,
        fatal: None,
        note_defs: Vec::new(),
        note_paras: None,
        para: None,
        table: Table::default(),
        alt: String::new(),
        saved: Vec::new(),
        note_nums: HashMap::new(),
    };
    w.run(&evs, true);
    match w.fatal {
        Some(e) => Err(e),
        None => Ok(w.doc),
    }
}
