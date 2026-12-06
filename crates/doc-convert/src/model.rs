//! The small intermediate model every reader fills and one renderer turns
//! into Markdown, so the three formats share their escaping and layout.

use crate::ExtractedImage;

/// One block of a document.
#[derive(Debug, Clone)]
pub(crate) enum Block {
    /// A heading of level 1 to 6 holding inline Markdown.
    Heading(u8, String),
    /// A paragraph of inline Markdown.
    Para(String),
    /// One list item at a nesting depth, in document order.
    Item {
        depth: usize,
        ordered: bool,
        text: String,
    },
    /// A table, header row first. Cells hold inline Markdown.
    Table(Vec<Vec<String>>),
    /// Text passed through exactly as written.
    Raw(String),
}

/// What a reader produces.
#[derive(Debug, Default)]
pub(crate) struct Doc {
    pub blocks: Vec<Block>,
    /// Footnote bodies, footnote `n` at index `n - 1`.
    pub footnotes: Vec<String>,
    pub images: Vec<ExtractedImage>,
    pub warnings: Vec<String>,
    /// Text that is the Markdown as it stands (plain text), bypassing layout.
    pub verbatim: Option<String>,
}

impl Doc {
    /// Record a warning once.
    pub(crate) fn warn(&mut self, msg: &str) {
        if !self.warnings.iter().any(|w| w == msg) {
            self.warnings.push(msg.to_string());
        }
    }
}

/// Escape text for inline Markdown.
pub(crate) fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c {
            '\\' | '*' | '_' | '`' | '[' | ']' | '<' | '>' | '|' | '~' => {
                out.push('\\');
                out.push(c);
            }
            _ => out.push(c),
        }
    }
    out
}

/// Escape a URL for the destination of a Markdown link or image.
pub(crate) fn escape_url(url: &str) -> String {
    let mut out = String::with_capacity(url.len());
    for c in url.chars() {
        match c {
            ' ' => out.push_str("%20"),
            '(' => out.push_str("%28"),
            ')' => out.push_str("%29"),
            '<' => out.push_str("%3C"),
            '>' => out.push_str("%3E"),
            '\n' | '\r' | '\t' => {}
            _ => out.push(c),
        }
    }
    out
}

/// Whether a link destination uses a scheme that is safe to keep.
pub(crate) fn safe_url(url: &str) -> bool {
    // Browsers ignore tabs, newlines and control characters inside a scheme,
    // and `escape_url` drops them, so compare without them.
    let u: String = url
        .chars()
        .filter(|c| !c.is_whitespace() && !c.is_control())
        .collect::<String>()
        .to_ascii_lowercase();
    !(u.starts_with("javascript:") || u.starts_with("vbscript:") || u.starts_with("data:"))
}

enum Piece {
    Run {
        bold: bool,
        italic: bool,
        text: String,
    },
    Raw(String),
}

/// Builds inline Markdown from styled runs, merging neighbours with the
/// same style so `**a** **b**` is `**a b**`.
#[derive(Default)]
pub(crate) struct Inline {
    pieces: Vec<Piece>,
}

impl Inline {
    /// Add plain text with a style; the text is escaped on output.
    pub(crate) fn run(&mut self, text: &str, bold: bool, italic: bool) {
        if text.is_empty() {
            return;
        }
        if let Some(Piece::Run {
            bold: b,
            italic: i,
            text: t,
        }) = self.pieces.last_mut()
            && *b == bold
            && *i == italic
        {
            t.push_str(text);
            return;
        }
        self.pieces.push(Piece::Run {
            bold,
            italic,
            text: text.to_string(),
        });
    }

    /// Add Markdown that is already formed (a link, an image, a note mark).
    pub(crate) fn raw(&mut self, md: &str) {
        if !md.is_empty() {
            self.pieces.push(Piece::Raw(md.to_string()));
        }
    }

    /// Whether anything visible was added.
    pub(crate) fn is_empty(&self) -> bool {
        self.pieces.iter().all(|p| match p {
            Piece::Run { text, .. } => text.trim().is_empty(),
            Piece::Raw(s) => s.is_empty(),
        })
    }

    /// Render to inline Markdown.
    pub(crate) fn finish(self) -> String {
        let mut out = String::new();
        for p in self.pieces {
            match p {
                Piece::Raw(s) => out.push_str(&s),
                Piece::Run { bold, italic, text } => {
                    let core = text.trim();
                    if core.is_empty() {
                        out.push_str(&text);
                        continue;
                    }
                    let lead = &text[..text.len() - text.trim_start().len()];
                    let trail = &text[text.trim_end().len()..];
                    out.push_str(lead);
                    let mark = match (bold, italic) {
                        (true, true) => "***",
                        (true, false) => "**",
                        (false, true) => "*",
                        (false, false) => "",
                    };
                    out.push_str(mark);
                    out.push_str(&escape(core));
                    out.push_str(mark);
                    out.push_str(trail);
                }
            }
        }
        out
    }
}

/// Collapse runs of whitespace (including newlines) to single spaces.
pub(crate) fn squash(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Keep a line from being read as a block marker.
fn escape_line_start(s: &str) -> String {
    let t = s.trim_start();
    let lead = s.len() - t.len();
    let digits = t.chars().take_while(char::is_ascii_digit).count();
    let after = &t[digits..];
    if digits > 0 && (after.starts_with('.') || after.starts_with(')')) {
        // Backslash escapes punctuation, so it goes before the delimiter.
        let at = lead + digits;
        return format!("{}\\{}", &s[..at], &s[at..]);
    }
    if t.starts_with('#') || t.starts_with('+') || t.starts_with('-') || t.starts_with('=') {
        format!("\\{s}")
    } else {
        s.to_string()
    }
}

/// Whether an item is numbered, for the top level only; nested items follow
/// their parent and never start a new list.
fn item_kind(b: &Block) -> Option<bool> {
    match b {
        Block::Item {
            depth: 0, ordered, ..
        } => Some(*ordered),
        Block::Item { .. } => None,
        _ => None,
    }
}

/// Render the document to Markdown.
pub(crate) fn render(doc: &Doc) -> String {
    if let Some(v) = &doc.verbatim {
        return v.clone();
    }
    let mut out = String::new();
    let mut counters: Vec<(bool, usize)> = Vec::new();
    let mut prev_item = false;
    let mut prev_ordered = false;
    for b in &doc.blocks {
        let is_item = matches!(b, Block::Item { .. });
        if !out.is_empty() {
            out.push_str(
                if is_item && prev_item && item_kind(b).is_none_or(|o| o == prev_ordered) {
                    "\n"
                } else {
                    "\n\n"
                },
            );
        }
        match b {
            Block::Heading(l, t) => {
                out.push_str(&"#".repeat(usize::from((*l).clamp(1, 6))));
                out.push(' ');
                out.push_str(&squash(t));
            }
            Block::Para(t) => {
                let t = t.trim();
                let escaped: Vec<String> = t.lines().map(escape_line_start).collect();
                out.push_str(&escaped.join("\n"));
            }
            Block::Item {
                depth,
                ordered,
                text,
            } => {
                if !prev_item {
                    counters.clear();
                }
                counters.truncate(depth + 1);
                while counters.len() <= *depth {
                    counters.push((*ordered, 0));
                }
                // A different kind of list at the same depth starts over.
                if counters[*depth].0 != *ordered {
                    counters[*depth] = (*ordered, 0);
                }
                counters[*depth].1 += 1;
                out.push_str(&"    ".repeat(*depth));
                if *ordered {
                    out.push_str(&format!("{}. ", counters[*depth].1));
                } else {
                    out.push_str("- ");
                }
                out.push_str(&squash(text));
            }
            Block::Table(rows) => out.push_str(&render_table(rows)),
            Block::Raw(t) => out.push_str(t),
        }
        prev_item = is_item;
        if let Some(o) = item_kind(b) {
            prev_ordered = o;
        }
    }
    if !doc.footnotes.is_empty() {
        out.push_str("\n\n");
        let notes: Vec<String> = doc
            .footnotes
            .iter()
            .enumerate()
            .map(|(i, t)| format!("[^{}]: {}", i + 1, squash(t)))
            .collect();
        out.push_str(&notes.join("\n"));
    }
    out.push('\n');
    if out.trim().is_empty() {
        out.clear();
    }
    out
}

fn render_table(rows: &[Vec<String>]) -> String {
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    if cols == 0 {
        return String::new();
    }
    let cell = |s: &str| escape_pipes(&squash(s));
    let line = |r: &[String]| {
        let mut cells: Vec<String> = r.iter().map(|c| cell(c)).collect();
        cells.resize(cols, String::new());
        format!("| {} |", cells.join(" | "))
    };
    let mut lines = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        lines.push(line(r));
        if i == 0 {
            lines.push(format!("|{}", " --- |".repeat(cols)));
        }
    }
    lines.join("\n")
}

/// Escape the `|` characters that are not already escaped.
fn escape_pipes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut escaped = false;
    for c in s.chars() {
        if c == '|' && !escaped {
            out.push('\\');
        }
        escaped = c == '\\' && !escaped;
        out.push(c);
    }
    out
}

/// Count words: whitespace separated tokens with a letter or digit.
pub(crate) fn count_words(md: &str) -> u64 {
    md.split_whitespace()
        .filter(|t| t.chars().any(char::is_alphanumeric))
        .count() as u64
}

/// Most columns and rows a rendered table keeps. Every row is padded to the
/// widest row, so without a cap one wide row beside many short ones would
/// square the output.
const MAX_TABLE_COLS: usize = 128;
const MAX_TABLE_ROWS: usize = 20_000;

impl Doc {
    /// Cut tables down to the render caps, with a warning when one is cut.
    pub(crate) fn cap_tables(&mut self) {
        let mut cut = false;
        for b in &mut self.blocks {
            if let Block::Table(rows) = b {
                if rows.len() > MAX_TABLE_ROWS {
                    rows.truncate(MAX_TABLE_ROWS);
                    cut = true;
                }
                for r in rows.iter_mut() {
                    if r.len() > MAX_TABLE_COLS {
                        r.truncate(MAX_TABLE_COLS);
                        cut = true;
                    }
                }
            }
        }
        if cut {
            self.warn("a very large table was cut to 128 columns and 20000 rows");
        }
    }
}
