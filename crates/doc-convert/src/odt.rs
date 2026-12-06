//! ODT: `content.xml` and `styles.xml`.

use std::collections::HashMap;

use crate::model::{Block, Doc, Inline, escape, escape_url, safe_url, squash};
use crate::xml::{Ev, events};
use crate::zipread::Archive;
use crate::{ConvertError, ImageIndex, Limits, add_image};

/// Names of text styles that are bold or italic, and list styles with the
/// ordered flag of each level.
#[derive(Default)]
struct Styles {
    text: HashMap<String, (bool, bool)>,
    lists: HashMap<String, Vec<(usize, bool)>>,
}

fn parse_styles(evs: &[Ev], out: &mut Styles) {
    let mut cur_style: Option<String> = None;
    let mut cur_list: Option<String> = None;
    for ev in evs {
        match ev {
            Ev::Start { name, .. } => match name.as_str() {
                "style" => cur_style = ev.attr("name").map(str::to_string),
                "text-properties" => {
                    if let Some(n) = cur_style.as_ref() {
                        let bold = ev.attr("font-weight").is_some_and(|w| {
                            w == "bold" || w.parse::<u32>().is_ok_and(|n| n >= 600)
                        });
                        let italic = ev
                            .attr("font-style")
                            .is_some_and(|s| s == "italic" || s == "oblique");
                        if bold || italic {
                            out.text.insert(n.clone(), (bold, italic));
                        }
                    }
                }
                "list-style" => {
                    cur_list = ev.attr("name").map(str::to_string);
                    if let Some(n) = cur_list.as_ref() {
                        out.lists.entry(n.clone()).or_default();
                    }
                }
                "list-level-style-number"
                | "list-level-style-bullet"
                | "list-level-style-image" => {
                    if let Some(n) = cur_list.as_ref() {
                        let lvl = ev.attr("level").and_then(|v| v.parse().ok()).unwrap_or(1);
                        out.lists
                            .entry(n.clone())
                            .or_default()
                            .push((lvl, name == "list-level-style-number"));
                    }
                }
                _ => {}
            },
            Ev::End(n) => match n.as_str() {
                "style" => cur_style = None,
                "list-style" => cur_list = None,
                _ => {}
            },
            Ev::Text(_) => {}
        }
    }
}

enum Kind {
    Heading(u8),
    Normal,
}

struct Para {
    kind: Kind,
    stack: Vec<(Inline, Option<String>)>,
}

#[derive(Default)]
struct Table {
    depth: usize,
    rows: Vec<Vec<String>>,
    row: Vec<String>,
    cell: Vec<String>,
    in_cell: bool,
}

#[derive(Default)]
struct Frame {
    name: String,
    href: Option<String>,
    title: String,
    desc: String,
}

struct Walker<'a, 'b> {
    styles: &'a Styles,
    ar: &'a mut Archive<'b>,
    doc: Doc,
    seen: ImageIndex,
    /// An archive limit hit while reading an image; it fails the conversion.
    fatal: Option<ConvertError>,
    paras: Vec<Para>,
    /// Open notes: collected paragraph texts.
    notes: Vec<Vec<String>>,
    /// Open lists: the style name in force (empty for none) and whether numbered.
    lists: Vec<(String, bool)>,
    fmt: Vec<(bool, bool)>,
    table: Table,
    frame: Option<Frame>,
    in_title: bool,
    in_desc: bool,
}

impl Walker<'_, '_> {
    fn top(&mut self) -> Option<&mut Inline> {
        self.paras
            .last_mut()
            .and_then(|p| p.stack.last_mut())
            .map(|(i, _)| i)
    }

    fn finish_para(&mut self) {
        let Some(mut p) = self.paras.pop() else {
            return;
        };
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
        if let Some(note) = self.notes.last_mut() {
            note.push(text);
        } else if self.table.depth > 0 && self.table.in_cell {
            self.table.cell.push(text);
        } else if let Kind::Heading(l) = p.kind {
            self.doc.blocks.push(Block::Heading(l, text));
        } else if let Some(ordered) = self.lists.last().map(|(_, o)| *o) {
            self.doc.blocks.push(Block::Item {
                depth: self.lists.len().saturating_sub(1).min(8),
                ordered,
                text,
            });
        } else {
            self.doc.blocks.push(Block::Para(text));
        }
    }

    fn image(&mut self, f: Frame) {
        let Some(href) = f.href else {
            return;
        };
        if href.contains("://") {
            self.doc.warn("a linked (not embedded) image was dropped");
            return;
        }
        if href.contains("..") || href.starts_with('/') {
            self.doc.warn("an image with an unsafe path was dropped");
            return;
        }
        if self.fatal.is_some() || self.seen.has_failed(&href) {
            return;
        }
        let read = match self.seen.name_of(&href) {
            Some(name) => Ok(Some(name.to_string())),
            None => self.ar.read(&href).map(|o| {
                o.map(|bytes| add_image(&mut self.doc.images, &mut self.seen, &href, bytes))
            }),
        };
        match read {
            Ok(Some(name)) => {
                let alt = if f.desc.trim().is_empty() {
                    if f.title.trim().is_empty() {
                        f.name
                    } else {
                        f.title
                    }
                } else {
                    f.desc
                };
                let md = format!(
                    "![{}]({})",
                    escape(squash(&alt).as_str()),
                    escape_url(&name)
                );
                if let Some(i) = self.top() {
                    i.raw(&md);
                }
            }
            Ok(None) => self
                .doc
                .warn("an embedded image is missing from the archive"),
            Err(ConvertError::ZipBomb) => self.fatal = Some(ConvertError::ZipBomb),
            Err(_) => {
                self.seen.mark_failed(&href);
                self.doc.warn("an embedded image could not be read");
            }
        }
    }

    fn run(&mut self, evs: &[Ev]) {
        // Depth counter for subtrees whose text must not reach the document.
        let mut skip = 0usize;
        for ev in evs {
            if skip > 0 {
                match ev {
                    Ev::Start { .. } => skip += 1,
                    Ev::End(_) => skip -= 1,
                    Ev::Text(_) => {}
                }
                continue;
            }
            match ev {
                Ev::Start { name, .. } => match name.as_str() {
                    "note-citation" | "deletion" | "tracked-changes" | "annotation" => skip = 1,
                    "h" => {
                        let l = ev
                            .attr("outline-level")
                            .and_then(|v| v.parse::<u8>().ok())
                            .unwrap_or(1)
                            .clamp(1, 6);
                        self.paras.push(Para {
                            kind: Kind::Heading(l),
                            stack: vec![(Inline::default(), None)],
                        });
                    }
                    "p" => self.paras.push(Para {
                        kind: Kind::Normal,
                        stack: vec![(Inline::default(), None)],
                    }),
                    "list" => {
                        // A nested list without a style name keeps the style of its parent.
                        let parent = self.lists.last();
                        let style = ev
                            .attr("style-name")
                            .map(str::to_string)
                            .or_else(|| parent.map(|(s, _)| s.clone()))
                            .unwrap_or_default();
                        let ordered = self.styles.lists.get(&style).map_or_else(
                            || parent.is_some_and(|(_, o)| *o),
                            |lv| {
                                let want = self.lists.len() + 1;
                                lv.iter().find(|(l, _)| *l == want).is_some_and(|(_, o)| *o)
                            },
                        );
                        self.lists.push((style, ordered));
                    }
                    "span" => {
                        let own = ev
                            .attr("style-name")
                            .and_then(|n| self.styles.text.get(n))
                            .copied()
                            .unwrap_or((false, false));
                        let (b, i) = self.fmt.last().copied().unwrap_or((false, false));
                        self.fmt.push((b || own.0, i || own.1));
                    }
                    "a" => {
                        let url = ev
                            .attr("href")
                            .filter(|h| !h.starts_with('#') && safe_url(h))
                            .map(str::to_string);
                        if let Some(p) = self.paras.last_mut() {
                            p.stack.push((Inline::default(), url));
                        }
                    }
                    "s" => {
                        let n = ev
                            .attr("c")
                            .and_then(|v| v.parse::<usize>().ok())
                            .unwrap_or(1)
                            .clamp(1, 64);
                        let (b, i) = self.fmt.last().copied().unwrap_or((false, false));
                        if let Some(inl) = self.top() {
                            inl.run(&" ".repeat(n), b, i);
                        }
                    }
                    "tab" => {
                        if let Some(inl) = self.top() {
                            inl.run(" ", false, false);
                        }
                    }
                    "line-break" => {
                        if let Some(inl) = self.top() {
                            inl.raw("  \n");
                        }
                    }
                    "note" => self.notes.push(Vec::new()),
                    "table" => {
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
                    "table-row" if self.table.depth == 1 => self.table.row = Vec::new(),
                    "table-cell" | "covered-table-cell" if self.table.depth == 1 => {
                        self.table.cell = Vec::new();
                        self.table.in_cell = true;
                        let span = ev
                            .attr("number-columns-spanned")
                            .and_then(|v| v.parse::<usize>().ok())
                            .unwrap_or(1)
                            .clamp(1, 64);
                        let rows = ev
                            .attr("number-rows-spanned")
                            .and_then(|v| v.parse::<usize>().ok())
                            .unwrap_or(1);
                        if span > 1 || rows > 1 || name == "covered-table-cell" {
                            self.doc
                                .warn("merged table cells were flattened into separate cells");
                        }
                    }
                    "frame" => {
                        self.frame = Some(Frame {
                            name: ev.attr("name").unwrap_or_default().to_string(),
                            ..Frame::default()
                        });
                    }
                    "image" => {
                        let href = ev.attr("href").map(str::to_string);
                        match self.frame.as_mut() {
                            Some(f) => f.href = href,
                            None => self.image(Frame {
                                href,
                                ..Frame::default()
                            }),
                        }
                    }
                    "title" if self.frame.is_some() => self.in_title = true,
                    "desc" if self.frame.is_some() => self.in_desc = true,
                    _ => {}
                },
                Ev::End(name) => match name.as_str() {
                    "h" | "p" => self.finish_para(),
                    "list" => {
                        self.lists.pop();
                    }
                    "span" => {
                        self.fmt.pop();
                    }
                    "a" => {
                        if let Some(p) = self.paras.last_mut()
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
                    "note" => {
                        if let Some(paras) = self.notes.pop() {
                            self.doc.footnotes.push(paras.join(" "));
                            let n = self.doc.footnotes.len();
                            if let Some(inl) = self.top() {
                                inl.raw(&format!("[^{n}]"));
                            }
                        }
                    }
                    "table-cell" | "covered-table-cell" if self.table.depth == 1 => {
                        let text = self.table.cell.join("<br>");
                        self.table.row.push(text);
                        self.table.in_cell = false;
                    }
                    "table-row" if self.table.depth == 1 => {
                        let mut row = std::mem::take(&mut self.table.row);
                        // Trailing empty cells are layout padding.
                        while row.last().is_some_and(String::is_empty) {
                            row.pop();
                        }
                        if !row.is_empty() {
                            self.table.rows.push(row);
                        }
                    }
                    "table" if self.table.depth > 0 => {
                        self.table.depth -= 1;
                        if self.table.depth == 0 {
                            let rows = std::mem::take(&mut self.table.rows);
                            if !rows.is_empty() {
                                self.doc.blocks.push(Block::Table(rows));
                            }
                        }
                    }
                    "frame" => {
                        if let Some(f) = self.frame.take() {
                            self.image(f);
                        }
                    }
                    "title" => self.in_title = false,
                    "desc" => self.in_desc = false,
                    _ => {}
                },
                Ev::Text(t) => {
                    if self.in_title || self.in_desc {
                        if let Some(f) = self.frame.as_mut() {
                            if self.in_title {
                                f.title.push_str(t);
                            } else {
                                f.desc.push_str(t);
                            }
                        }
                    } else {
                        let (b, i) = self.fmt.last().copied().unwrap_or((false, false));
                        // ODF collapses source whitespace; `text:s` adds it back.
                        let mut collapsed = String::with_capacity(t.len());
                        let mut last_space = false;
                        for c in t.chars() {
                            if c.is_whitespace() {
                                if !last_space {
                                    collapsed.push(' ');
                                }
                                last_space = true;
                            } else {
                                collapsed.push(c);
                                last_space = false;
                            }
                        }
                        if let Some(inl) = self.top() {
                            inl.run(&collapsed, b, i);
                        }
                    }
                }
            }
        }
        while !self.paras.is_empty() {
            self.finish_para();
        }
    }
}

/// Convert an ODT file to the intermediate model.
pub(crate) fn read(bytes: &[u8], limits: &Limits) -> Result<Doc, ConvertError> {
    let mut ar = Archive::open(bytes, limits)?;
    if let Some(m) = ar.read("mimetype")?
        && !m.starts_with(b"application/vnd.oasis.opendocument.text")
    {
        return Err(ConvertError::Malformed(
            "mimetype is not an OpenDocument text document".into(),
        ));
    }
    let content = ar.require("content.xml")?;
    let content_ev = events(&content, "content.xml")?;
    let mut styles = Styles::default();
    if let Some(s) = ar.read("styles.xml")? {
        parse_styles(&events(&s, "styles.xml")?, &mut styles);
    }
    parse_styles(&content_ev, &mut styles);
    let mut w = Walker {
        styles: &styles,
        ar: &mut ar,
        doc: Doc::default(),
        seen: ImageIndex::default(),
        fatal: None,
        paras: Vec::new(),
        notes: Vec::new(),
        lists: Vec::new(),
        fmt: Vec::new(),
        table: Table::default(),
        frame: None,
        in_title: false,
        in_desc: false,
    };
    w.run(&content_ev);
    match w.fatal {
        Some(e) => Err(e),
        None => Ok(w.doc),
    }
}
