//! HTML: parsed with html5ever into a small tree, then mapped to Markdown.
//! Scripts, styles, frames, forms and event attributes are dropped, and
//! images are referenced by URL, never fetched.

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::{Rc, Weak};

use html5ever::tendril::{StrTendril, TendrilSink};
use html5ever::tree_builder::{ElementFlags, NodeOrText, QuirksMode, TreeSink};
use html5ever::{Attribute, ExpandedName, ParseOpts, QualName, local_name, ns, parse_document};

use crate::ConvertError;
use crate::model::{Block, Doc, Inline, escape, escape_url, render, safe_url, squash};

/// How deep the mapper follows nesting before it stops and warns.
const MAX_DEPTH: usize = 400;

enum Data {
    Document,
    Element(RefCell<Vec<(String, String)>>),
    Text(RefCell<String>),
    Other,
}

struct Node {
    data: Data,
    name: QualName,
    parent: RefCell<Weak<Node>>,
    children: RefCell<Vec<Rc<Node>>>,
}

impl Drop for Node {
    /// Free a deep tree without recursing.
    fn drop(&mut self) {
        let mut stack = std::mem::take(self.children.get_mut());
        while let Some(n) = stack.pop() {
            if let Ok(mut n) = Rc::try_unwrap(n) {
                stack.append(n.children.get_mut());
            }
        }
    }
}

fn blank_name() -> QualName {
    QualName::new(None, ns!(), local_name!(""))
}

fn new_node(data: Data, name: QualName) -> Rc<Node> {
    Rc::new(Node {
        data,
        name,
        parent: RefCell::new(Weak::new()),
        children: RefCell::new(Vec::new()),
    })
}

struct Sink {
    document: Rc<Node>,
}

impl Sink {
    fn detach(target: &Rc<Node>) {
        let parent = target.parent.borrow().upgrade();
        if let Some(p) = parent {
            p.children.borrow_mut().retain(|c| !Rc::ptr_eq(c, target));
        }
        *target.parent.borrow_mut() = Weak::new();
    }

    fn push_text(parent: &Rc<Node>, text: &str, at: Option<usize>) {
        let mut kids = parent.children.borrow_mut();
        let idx = at.unwrap_or(kids.len());
        if idx > 0
            && let Some(prev) = kids.get(idx - 1)
            && let Data::Text(t) = &prev.data
        {
            t.borrow_mut().push_str(text);
            return;
        }
        let n = new_node(Data::Text(RefCell::new(text.to_string())), blank_name());
        *n.parent.borrow_mut() = Rc::downgrade(parent);
        kids.insert(idx, n);
    }
}

impl TreeSink for Sink {
    type Handle = Rc<Node>;
    type Output = Rc<Node>;
    type ElemName<'a> = ExpandedName<'a>;

    fn finish(self) -> Rc<Node> {
        self.document
    }

    fn parse_error(&self, _msg: Cow<'static, str>) {}

    fn get_document(&self) -> Rc<Node> {
        self.document.clone()
    }

    fn elem_name<'a>(&'a self, target: &'a Rc<Node>) -> ExpandedName<'a> {
        target.name.expanded()
    }

    fn create_element(
        &self,
        name: QualName,
        attrs: Vec<Attribute>,
        _flags: ElementFlags,
    ) -> Rc<Node> {
        let attrs = attrs
            .into_iter()
            .map(|a| (a.name.local.to_string(), a.value.to_string()))
            .collect();
        new_node(Data::Element(RefCell::new(attrs)), name)
    }

    fn create_comment(&self, _text: StrTendril) -> Rc<Node> {
        new_node(Data::Other, blank_name())
    }

    fn create_pi(&self, _target: StrTendril, _data: StrTendril) -> Rc<Node> {
        new_node(Data::Other, blank_name())
    }

    fn append(&self, parent: &Rc<Node>, child: NodeOrText<Rc<Node>>) {
        match child {
            NodeOrText::AppendText(t) => Self::push_text(parent, &t, None),
            NodeOrText::AppendNode(n) => {
                Self::detach(&n);
                *n.parent.borrow_mut() = Rc::downgrade(parent);
                parent.children.borrow_mut().push(n);
            }
        }
    }

    fn append_based_on_parent_node(
        &self,
        element: &Rc<Node>,
        prev_element: &Rc<Node>,
        child: NodeOrText<Rc<Node>>,
    ) {
        if element.parent.borrow().upgrade().is_some() {
            self.append_before_sibling(element, child);
        } else {
            self.append(prev_element, child);
        }
    }

    fn append_doctype_to_document(
        &self,
        _name: StrTendril,
        _public: StrTendril,
        _system: StrTendril,
    ) {
    }

    fn get_template_contents(&self, target: &Rc<Node>) -> Rc<Node> {
        target.clone()
    }

    fn same_node(&self, x: &Rc<Node>, y: &Rc<Node>) -> bool {
        Rc::ptr_eq(x, y)
    }

    fn set_quirks_mode(&self, _mode: QuirksMode) {}

    fn append_before_sibling(&self, sibling: &Rc<Node>, new_node: NodeOrText<Rc<Node>>) {
        let Some(parent) = sibling.parent.borrow().upgrade() else {
            return;
        };
        if let NodeOrText::AppendNode(n) = &new_node {
            Self::detach(n);
        }
        let idx = parent
            .children
            .borrow()
            .iter()
            .position(|c| Rc::ptr_eq(c, sibling))
            .unwrap_or(0);
        match new_node {
            NodeOrText::AppendText(t) => Self::push_text(&parent, &t, Some(idx)),
            NodeOrText::AppendNode(n) => {
                *n.parent.borrow_mut() = Rc::downgrade(&parent);
                parent.children.borrow_mut().insert(idx, n);
            }
        }
    }

    fn add_attrs_if_missing(&self, target: &Rc<Node>, attrs: Vec<Attribute>) {
        if let Data::Element(existing) = &target.data {
            let mut existing = existing.borrow_mut();
            for a in attrs {
                let key = a.name.local.to_string();
                if !existing.iter().any(|(k, _)| *k == key) {
                    existing.push((key, a.value.to_string()));
                }
            }
        }
    }

    fn remove_from_parent(&self, target: &Rc<Node>) {
        Self::detach(target);
    }

    fn reparent_children(&self, node: &Rc<Node>, new_parent: &Rc<Node>) {
        let moved: Vec<Rc<Node>> = std::mem::take(&mut *node.children.borrow_mut());
        for c in &moved {
            *c.parent.borrow_mut() = Rc::downgrade(new_parent);
        }
        new_parent.children.borrow_mut().extend(moved);
    }
}

fn tag(n: &Node) -> Option<&str> {
    match n.data {
        Data::Element(_) => Some(&n.name.local),
        _ => None,
    }
}

fn attr(n: &Node, key: &str) -> Option<String> {
    match &n.data {
        Data::Element(a) => a
            .borrow()
            .iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.clone()),
        _ => None,
    }
}

fn is_skipped(t: &str) -> bool {
    matches!(
        t,
        "script"
            | "style"
            | "iframe"
            | "frame"
            | "frameset"
            | "form"
            | "noscript"
            | "template"
            | "head"
            | "object"
            | "embed"
            | "applet"
            | "button"
            | "input"
            | "select"
            | "textarea"
            | "svg"
            | "math"
            | "canvas"
            | "audio"
            | "video"
            | "link"
            | "meta"
            | "title"
            | "base"
    )
}

fn is_block(t: &str) -> bool {
    matches!(
        t,
        "p" | "div"
            | "section"
            | "article"
            | "main"
            | "header"
            | "footer"
            | "nav"
            | "aside"
            | "figure"
            | "figcaption"
            | "blockquote"
            | "address"
            | "details"
            | "summary"
            | "body"
            | "html"
            | "dl"
            | "dt"
            | "dd"
            | "center"
            | "ul"
            | "ol"
            | "table"
            | "pre"
            | "hr"
            | "h1"
            | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "fieldset"
            | "legend"
    )
}

struct Mapper {
    doc: Doc,
    deep: bool,
    /// Open block quotes; nesting beyond [`MAX_QUOTES`] is flattened.
    quotes: usize,
}

/// Block quotes nested deeper than this lose their `>` marks, since each
/// level re-renders everything inside it.
const MAX_QUOTES: usize = 8;

type Fmt = (bool, bool);

impl Mapper {
    fn flow(&mut self, node: &Rc<Node>, depth: usize) {
        if depth > MAX_DEPTH {
            self.note_deep();
            return;
        }
        let mut buf = Inline::default();
        let kids: Vec<Rc<Node>> = node.children.borrow().clone();
        for k in &kids {
            match tag(k) {
                Some(t) if is_skipped(t) => {}
                Some(t) if is_block(t) => {
                    self.flush(&mut buf);
                    self.block(k, t, depth + 1);
                }
                _ => self.inline(k, &mut buf, (false, false), depth + 1),
            }
        }
        self.flush(&mut buf);
    }

    fn note_deep(&mut self) {
        if !self.deep {
            self.deep = true;
            self.doc
                .warn("markup nested too deeply; the deepest content was dropped");
        }
    }

    fn flush(&mut self, buf: &mut Inline) {
        let inl = std::mem::take(buf);
        if !inl.is_empty() {
            self.doc.blocks.push(Block::Para(inl.finish()));
        }
    }

    fn block(&mut self, node: &Rc<Node>, t: &str, depth: usize) {
        match t {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let level = t.as_bytes().get(1).map_or(1, |b| b - b'0');
                let mut buf = Inline::default();
                self.inline_children(node, &mut buf, (false, false), depth);
                if !buf.is_empty() {
                    self.doc.blocks.push(Block::Heading(level, buf.finish()));
                }
            }
            "ul" | "ol" => self.list(node, 0, t == "ol", depth),
            "table" => self.table(node, depth),
            "pre" => {
                let text = text_of(node);
                let text = text.trim_matches('\n');
                if !text.trim().is_empty() {
                    let longest = longest_run(text, '`');
                    let fence = "`".repeat(longest.max(2) + 1);
                    self.doc
                        .blocks
                        .push(Block::Raw(format!("{fence}\n{text}\n{fence}")));
                }
            }
            "hr" => self.doc.blocks.push(Block::Raw("---".into())),
            "blockquote" if self.quotes >= MAX_QUOTES => {
                self.doc.warn("deeply nested block quotes were flattened");
                self.flow(node, depth);
            }
            "blockquote" => {
                let mut inner = Mapper {
                    doc: Doc::default(),
                    deep: self.deep,
                    quotes: self.quotes + 1,
                };
                inner.flow(node, depth);
                // Cap before rendering: a quoted table is padded to its widest row.
                inner.doc.cap_tables();
                for w in inner.doc.warnings {
                    self.doc.warn(&w);
                }
                let md = render(&Doc {
                    blocks: inner.doc.blocks,
                    ..Doc::default()
                });
                let quoted: Vec<String> = md
                    .trim_end()
                    .lines()
                    .map(|l| {
                        if l.is_empty() {
                            ">".into()
                        } else {
                            format!("> {l}")
                        }
                    })
                    .collect();
                if !quoted.is_empty() {
                    self.doc.blocks.push(Block::Raw(quoted.join("\n")));
                }
            }
            _ => self.flow(node, depth),
        }
    }

    fn list(&mut self, node: &Rc<Node>, level: usize, ordered: bool, depth: usize) {
        if depth > MAX_DEPTH {
            self.note_deep();
            return;
        }
        let kids: Vec<Rc<Node>> = node.children.borrow().clone();
        for li in kids.iter().filter(|k| tag(k) == Some("li")) {
            let mut buf = Inline::default();
            let mut kids2: Vec<Rc<Node>> = li.children.borrow().clone();
            kids2.reverse();
            let mut pending = false;
            while let Some(k) = kids2.pop() {
                match tag(&k) {
                    Some(t @ ("ul" | "ol")) => {
                        self.item(&mut buf, level.min(8), ordered);
                        pending = false;
                        self.list(&k, level + 1, t == "ol", depth + 1);
                    }
                    Some(t) if is_skipped(t) => {}
                    Some(t) if is_block(t) => {
                        if pending {
                            buf.run(" ", false, false);
                        }
                        self.inline_children(&k, &mut buf, (false, false), depth + 1);
                        pending = true;
                    }
                    _ => self.inline(&k, &mut buf, (false, false), depth + 1),
                }
            }
            self.item(&mut buf, level.min(8), ordered);
        }
    }

    fn item(&mut self, buf: &mut Inline, depth: usize, ordered: bool) {
        let inl = std::mem::take(buf);
        if !inl.is_empty() {
            self.doc.blocks.push(Block::Item {
                depth,
                ordered,
                text: inl.finish(),
            });
        }
    }

    fn table(&mut self, node: &Rc<Node>, depth: usize) {
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut stack: Vec<Rc<Node>> = node.children.borrow().iter().rev().cloned().collect();
        let mut merged = false;
        while let Some(n) = stack.pop() {
            match tag(&n) {
                Some("thead" | "tbody" | "tfoot") => {
                    stack.extend(n.children.borrow().iter().rev().cloned());
                }
                Some("tr") => {
                    let mut row = Vec::new();
                    let cells: Vec<Rc<Node>> = n.children.borrow().clone();
                    for c in cells.iter().filter(|c| matches!(tag(c), Some("td" | "th"))) {
                        let mut buf = Inline::default();
                        self.inline_children(c, &mut buf, (false, false), depth + 1);
                        row.push(buf.finish());
                        let span = attr(c, "colspan")
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(1)
                            .clamp(1, 64);
                        let rspan = attr(c, "rowspan")
                            .and_then(|v| v.trim().parse::<usize>().ok())
                            .unwrap_or(1);
                        if span > 1 || rspan > 1 {
                            merged = true;
                        }
                        for _ in 1..span {
                            row.push(String::new());
                        }
                    }
                    if !row.is_empty() {
                        rows.push(row);
                    }
                }
                _ => {}
            }
        }
        if merged {
            self.doc
                .warn("merged table cells were flattened into separate cells");
        }
        if !rows.is_empty() {
            self.doc.blocks.push(Block::Table(rows));
        }
    }

    fn inline_children(&mut self, node: &Rc<Node>, buf: &mut Inline, fmt: Fmt, depth: usize) {
        if depth > MAX_DEPTH {
            self.note_deep();
            return;
        }
        let kids: Vec<Rc<Node>> = node.children.borrow().clone();
        for k in &kids {
            self.inline(k, buf, fmt, depth + 1);
        }
    }

    fn inline(&mut self, node: &Rc<Node>, buf: &mut Inline, fmt: Fmt, depth: usize) {
        if depth > MAX_DEPTH {
            self.note_deep();
            return;
        }
        match &node.data {
            Data::Text(t) => {
                let t = t.borrow();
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
                buf.run(&collapsed, fmt.0, fmt.1);
            }
            Data::Element(_) => {
                let Some(t) = tag(node) else { return };
                if is_skipped(t) {
                    return;
                }
                match t {
                    "strong" | "b" => self.inline_children(node, buf, (true, fmt.1), depth),
                    "em" | "i" | "cite" | "dfn" | "var" => {
                        self.inline_children(node, buf, (fmt.0, true), depth);
                    }
                    "code" | "kbd" | "samp" | "tt" => {
                        let text = squash(&text_of(node));
                        if !text.is_empty() {
                            let fence = "`".repeat(longest_run(&text, '`') + 1);
                            let pad = if text.starts_with('`') || text.ends_with('`') {
                                " "
                            } else {
                                ""
                            };
                            buf.raw(&format!("{fence}{pad}{text}{pad}{fence}"));
                        }
                    }
                    "br" => buf.raw("  \n"),
                    "img" => {
                        if let Some(src) =
                            attr(node, "src").filter(|s| safe_url(s) && !s.trim().is_empty())
                        {
                            let alt = attr(node, "alt").unwrap_or_default();
                            buf.raw(&format!(
                                "![{}]({})",
                                escape(&squash(&alt)),
                                escape_url(src.trim())
                            ));
                            self.doc
                                .warn("images are referenced by URL and were not fetched");
                        }
                    }
                    "a" => {
                        let href = attr(node, "href")
                            .map(|h| h.trim().to_string())
                            .filter(|h| !h.is_empty() && safe_url(h));
                        let mut inner = Inline::default();
                        self.inline_children(node, &mut inner, fmt, depth);
                        let empty = inner.is_empty();
                        let text = inner.finish();
                        match href {
                            Some(h) if !empty => {
                                buf.raw(&format!("[{}]({})", text.trim(), escape_url(&h)));
                            }
                            _ => buf.raw(&text),
                        }
                    }
                    _ => {
                        if is_block(t) {
                            buf.run(" ", false, false);
                        }
                        self.inline_children(node, buf, fmt, depth);
                        if is_block(t) {
                            buf.run(" ", false, false);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

fn longest_run(s: &str, ch: char) -> usize {
    let (mut best, mut cur) = (0, 0);
    for c in s.chars() {
        if c == ch {
            cur += 1;
            best = best.max(cur);
        } else {
            cur = 0;
        }
    }
    best
}

/// The text content of a node, without descending into skipped elements.
fn text_of(node: &Rc<Node>) -> String {
    let mut out = String::new();
    let mut stack = vec![node.clone()];
    while let Some(n) = stack.pop() {
        match &n.data {
            Data::Text(t) => out.push_str(&t.borrow()),
            Data::Element(_) => {
                if tag(&n).is_some_and(is_skipped) {
                    continue;
                }
                if tag(&n) == Some("br") {
                    out.push('\n');
                }
                stack.extend(n.children.borrow().iter().rev().cloned());
            }
            _ => stack.extend(n.children.borrow().iter().rev().cloned()),
        }
    }
    out
}

/// Convert HTML to the intermediate model.
pub(crate) fn read(bytes: &[u8]) -> Result<Doc, ConvertError> {
    check_nesting(bytes)?;
    let sink = Sink {
        document: new_node(Data::Document, blank_name()),
    };
    let root = parse_document(sink, ParseOpts::default())
        .from_utf8()
        .one(bytes);
    let mut m = Mapper {
        doc: Doc::default(),
        deep: false,
        quotes: 0,
    };
    m.flow(&root, 0);
    Ok(m.doc)
}

/// The deepest element nesting accepted. html5ever scans its stack of open
/// elements for many tags, so its cost grows with depth times tag count; a
/// 10 MiB file of `<div>` would run for hours. Counting depth first with a
/// cheap scan refuses that input before the parser sees it.
const MAX_NESTING: usize = 512;

/// Elements that never hold children or close themselves implicitly, so they
/// do not deepen the nesting.
fn is_flat(name: &str) -> bool {
    matches!(
        name,
        "area"
            | "base"
            | "br"
            | "col"
            | "embed"
            | "hr"
            | "img"
            | "input"
            | "link"
            | "meta"
            | "source"
            | "track"
            | "wbr"
            | "p"
            | "li"
            | "dt"
            | "dd"
            | "tr"
            | "td"
            | "th"
            | "thead"
            | "tbody"
            | "tfoot"
            | "option"
            | "optgroup"
            | "colgroup"
            | "caption"
            | "rt"
            | "rp"
            | "html"
            | "head"
            | "body"
    )
}

/// Refuse input whose element nesting is deeper than [`MAX_NESTING`].
///
/// A light tokenizer: it skips comments, the text of raw text elements such
/// as `script` and quoted attribute values, and keeps a stack of open names
/// so a closing tag with no matching open element changes nothing, as in the
/// HTML tree builder.
fn check_nesting(bytes: &[u8]) -> Result<(), ConvertError> {
    let mut stack: Vec<String> = Vec::new();
    // How many times each name is open, so an unmatched close is O(1).
    let mut open: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        let rest = &bytes[i + 1..];
        if rest.starts_with(b"!--") {
            match rest.windows(3).position(|w| w == b"-->") {
                Some(end) => i += 1 + end + 3,
                None => return Ok(()),
            }
            continue;
        }
        let closing = rest.first() == Some(&b'/');
        let name: String = rest
            .get(usize::from(closing)..)
            .unwrap_or_default()
            .iter()
            .take_while(|b| b.is_ascii_alphanumeric())
            .map(|b| b.to_ascii_lowercase() as char)
            .collect();
        i += 1;
        if name.is_empty() {
            continue;
        }
        // Step over the rest of the tag, honouring quoted attribute values.
        let mut j = i + usize::from(closing) + name.len();
        let mut quote: Option<u8> = None;
        while j < bytes.len() {
            match (quote, bytes[j]) {
                (None, b'>') => break,
                (None, q @ (b'"' | b'\'')) => quote = Some(q),
                (Some(q), c) if c == q => quote = None,
                _ => {}
            }
            j += 1;
        }
        i = (j + 1).min(bytes.len());
        if is_flat(&name) {
            continue;
        }
        if closing {
            if open.get(&name).is_some_and(|c| *c > 0)
                && let Some(pos) = stack.iter().rposition(|n| *n == name)
            {
                for gone in stack.drain(pos..) {
                    if let Some(c) = open.get_mut(&gone) {
                        *c -= 1;
                    }
                }
            }
            continue;
        }
        let raw = matches!(
            name.as_str(),
            "script" | "style" | "textarea" | "title" | "xmp" | "iframe" | "noembed" | "noframes"
        );
        if raw {
            // The text up to the matching close tag is not markup.
            let close = format!("</{name}");
            match bytes[i..]
                .windows(close.len())
                .position(|w| w.eq_ignore_ascii_case(close.as_bytes()))
            {
                Some(p) => i += p,
                None => return Ok(()),
            }
            continue;
        }
        // HTML ignores the slash of `<div/>`, so it opens an element too.
        *open.entry(name.clone()).or_insert(0) += 1;
        stack.push(name);
        if stack.len() > MAX_NESTING {
            return Err(ConvertError::Malformed(format!(
                "HTML is nested deeper than {MAX_NESTING} levels"
            )));
        }
    }
    Ok(())
}
