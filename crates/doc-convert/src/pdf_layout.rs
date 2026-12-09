//! Turns the positioned text runs and image boxes of PDF pages into the
//! shared document model: reading order, paragraphs, headings, lists and
//! tables, all inferred from positions and font sizes.

use std::collections::{BTreeSet, HashMap};

use crate::model::{Block, Doc, escape};

/// One piece of text as the content stream placed it, in page space.
#[derive(Debug, Clone)]
pub(crate) struct Run {
    pub x: f32,
    pub y: f32,
    /// Estimated advance width.
    pub w: f32,
    pub size: f32,
    pub text: String,
}

/// An image placed on a page, in page space.
#[derive(Debug, Clone)]
pub(crate) struct PageImage {
    pub name: String,
    pub x0: f32,
    pub x1: f32,
    pub y_top: f32,
}

/// Everything extracted from one page.
#[derive(Debug, Default)]
pub(crate) struct PageData {
    pub number: u32,
    /// Lower edge and height of the page in page space.
    pub bottom: f32,
    pub height: f32,
    pub runs: Vec<Run>,
    pub images: Vec<PageImage>,
}

#[derive(Debug, Clone)]
struct Cell {
    x0: f32,
    x1: f32,
    text: String,
}

#[derive(Debug, Clone)]
struct Line {
    x0: f32,
    y: f32,
    size: f32,
    cells: Vec<Cell>,
}

impl Line {
    fn text(&self) -> String {
        self.cells
            .iter()
            .map(|c| c.text.as_str())
            .collect::<Vec<_>>()
            .join(" ")
    }
}

enum Elem {
    Line(Line),
    Image(String),
}

/// Round a size to half points, as a map key.
fn size_key(s: f32) -> i32 {
    (s * 2.0).round() as i32
}

/// The font size that carries the most characters.
fn body_size(pages: &[PageData]) -> f32 {
    let mut by: HashMap<i32, usize> = HashMap::new();
    for p in pages {
        for r in &p.runs {
            *by.entry(size_key(r.size)).or_default() += r.text.chars().count();
        }
    }
    by.into_iter()
        .max_by_key(|(k, n)| (*n, -*k))
        .map_or(10.0, |(k, _)| k as f32 / 2.0)
}

/// The x of a vertical gutter that splits the page into two columns.
fn find_gutter(runs: &[Run]) -> Option<f32> {
    let min_x = runs.iter().map(|r| r.x).fold(f32::INFINITY, f32::min);
    let max_x = runs
        .iter()
        .map(|r| r.x + r.w)
        .fold(f32::NEG_INFINITY, f32::max);
    let width = max_x - min_x;
    if !width.is_finite() || width <= 100.0 || runs.len() < 6 {
        return None;
    }
    let total = runs.len();
    // Characters and baseline of every run, worked out once.
    let chars: Vec<usize> = runs.iter().map(|r| r.text.chars().count()).collect();
    let mut order: Vec<usize> = (0..total).collect();
    order.sort_by(|a, b| runs[*b].y.total_cmp(&runs[*a].y));
    let mut line_of = vec![0usize; total];
    let mut lines = 0usize;
    let mut last_y = f32::NAN;
    for i in order {
        let r = &runs[i];
        if lines == 0 || (last_y - r.y).abs() > 0.5 * r.size.max(1.0) {
            lines += 1;
            last_y = r.y;
        }
        line_of[i] = lines - 1;
    }
    // A side holds text when at least three baselines carry 15 characters of
    // it, however the producer split those characters into runs.
    let mut by_line = vec![[0usize; 2]; lines];
    let mut valid = |g: f32| -> bool {
        by_line.iter_mut().for_each(|l| *l = [0, 0]);
        let mut cross = 0usize;
        for (i, r) in runs.iter().enumerate() {
            if r.x + r.w <= g {
                by_line[line_of[i]][0] += chars[i];
            } else if r.x >= g {
                by_line[line_of[i]][1] += chars[i];
            } else {
                cross += 1;
            }
        }
        let side = |k: usize| by_line.iter().filter(|l| l[k] >= 15).count() >= 3;
        side(0) && side(1) && cross * 10 <= total
    };
    let mut best: Option<(f32, f32)> = None;
    let mut start: Option<f32> = None;
    // A fixed number of candidates, so the cost never depends on the page width.
    const STEPS: u32 = 150;
    let from = min_x + width * 0.25;
    let step = width * 0.5 / STEPS as f32;
    let mut g = from;
    for k in 0..=STEPS {
        g = from + step * k as f32;
        if valid(g) {
            start.get_or_insert(g);
        } else if let Some(s) = start.take() {
            let span = g - s;
            if best.is_none_or(|(_, b)| span > b) {
                best = Some((s, span));
            }
        }
    }
    if let Some(s) = start {
        let span = g - s;
        if best.is_none_or(|(_, b)| span > b) {
            best = Some((s, span));
        }
    }
    best.filter(|(_, span)| *span >= 6.0)
        .map(|(s, span)| s + span / 2.0)
}

/// Group runs on one baseline into lines, merging close runs into cells.
fn make_lines(mut runs: Vec<&Run>) -> Vec<Line> {
    runs.sort_by(|a, b| b.y.total_cmp(&a.y).then(a.x.total_cmp(&b.x)));
    let mut groups: Vec<Vec<&Run>> = Vec::new();
    for r in runs {
        if let Some(g) = groups.last_mut()
            && (g[0].y - r.y).abs() <= 0.5 * r.size.max(g[0].size)
        {
            g.push(r);
            continue;
        }
        groups.push(vec![r]);
    }
    let mut lines = Vec::new();
    for mut g in groups {
        g.sort_by(|a, b| a.x.total_cmp(&b.x));
        let mut cells: Vec<Cell> = Vec::new();
        let mut chars_by_size: HashMap<i32, usize> = HashMap::new();
        for r in &g {
            *chars_by_size.entry(size_key(r.size)).or_default() += r.text.trim().chars().count();
            let gap_limit = r.size.max(1.0);
            if let Some(c) = cells.last_mut()
                && r.x - c.x1 <= gap_limit
            {
                if r.x - c.x1 > 0.12 * r.size && !c.text.ends_with(' ') && !r.text.starts_with(' ')
                {
                    c.text.push(' ');
                }
                c.text.push_str(&r.text);
                c.x1 = c.x1.max(r.x + r.w);
                continue;
            }
            cells.push(Cell {
                x0: r.x,
                x1: r.x + r.w,
                text: r.text.clone(),
            });
        }
        for c in &mut cells {
            c.text = c.text.split_whitespace().collect::<Vec<_>>().join(" ");
        }
        cells.retain(|c| !c.text.is_empty());
        if cells.is_empty() {
            continue;
        }
        let size = chars_by_size
            .into_iter()
            .max_by_key(|(k, n)| (*n, *k))
            .map_or(g[0].size, |(k, _)| k as f32 / 2.0);
        lines.push(Line {
            x0: cells[0].x0,
            y: g[0].y,
            size,
            cells,
        });
    }
    lines
}

/// The elements of one page in reading order.
fn page_elems(page: &PageData) -> Vec<Elem> {
    let gutter = find_gutter(&page.runs);
    let region_of_run = |r: &Run| match gutter {
        Some(g) if r.x + r.w <= g => 1u8,
        Some(g) if r.x >= g => 2,
        _ => 0,
    };
    let mut buckets: [Vec<&Run>; 3] = [Vec::new(), Vec::new(), Vec::new()];
    for r in &page.runs {
        buckets[usize::from(region_of_run(r))].push(r);
    }
    // (region, y, element)
    let mut all: Vec<(u8, f32, Elem)> = Vec::new();
    for (region, bucket) in buckets.into_iter().enumerate() {
        for l in make_lines(bucket) {
            all.push((region as u8, l.y, Elem::Line(l)));
        }
    }
    for im in &page.images {
        let region = match gutter {
            Some(g) if im.x1 <= g => 1,
            Some(g) if im.x0 >= g => 2,
            _ => 0,
        };
        all.push((region, im.y_top, Elem::Image(im.name.clone())));
    }
    let mut full_ys: Vec<f32> = all
        .iter()
        .filter(|(r, ..)| *r == 0)
        .map(|(_, y, _)| *y)
        .collect();
    full_ys.sort_by(|a, b| b.total_cmp(a));
    // A full width element closes the band of column elements above it.
    let band = |y: f32| full_ys.partition_point(|fy| *fy > y);
    let mut keyed: Vec<((usize, u8, i64), Elem)> = all
        .into_iter()
        .map(|(region, y, e)| {
            let b = band(y);
            // Column elements sit above the full width line that ends their
            // band, which has `b` full width lines above it, hence region 3.
            let order = if region == 0 { 3 } else { region };
            ((b, order, -((y * 100.0) as i64)), e)
        })
        .collect();
    keyed.sort_by_key(|(k, _)| *k);
    keyed.into_iter().map(|(_, e)| e).collect()
}

/// Lowercase, digits as `#`, blanks collapsed: what a repeated header or
/// footer looks like across pages.
fn normalize(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_ascii_digit() { '#' } else { c })
        .collect::<String>()
        .to_lowercase()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

/// Drop lines in the top or bottom band of most pages that repeat.
fn drop_headers_footers(data: &[PageData], pages: &[Vec<Elem>], drop: &mut [BTreeSet<usize>]) {
    if pages.len() < 3 {
        return;
    }
    let mut seen: HashMap<String, usize> = HashMap::new();
    let mut edges: Vec<Vec<(usize, String)>> = Vec::new();
    for (elems, d) in pages.iter().zip(data) {
        let height = if d.height > 1.0 { d.height } else { 792.0 };
        let (top_band, bottom_band) = (d.bottom + height * 0.88, d.bottom + height * 0.12);
        let mut lines: Vec<(usize, f32, &Line)> = elems
            .iter()
            .enumerate()
            .filter_map(|(i, e)| match e {
                Elem::Line(l) => Some((i, l.y, l)),
                Elem::Image(_) => None,
            })
            .collect();
        lines.sort_by(|a, b| b.1.total_cmp(&a.1));
        let n = lines.len();
        // A short page has nothing but a header and a footer at its edges.
        let edge = if n >= 6 { 2 } else { 1 };
        let mut e: Vec<(usize, String)> = Vec::new();
        // Only the few lines at the edges are ever turned into strings.
        for (k, (i, y, l)) in lines.into_iter().enumerate() {
            let at_top = k < edge && y >= top_band;
            let at_bottom = k + edge >= n && y <= bottom_band;
            if at_top || at_bottom {
                let t = normalize(&l.text());
                if !t.is_empty() {
                    e.push((i, t));
                }
            }
        }
        let keys: BTreeSet<&String> = e.iter().map(|(_, t)| t).collect();
        for k in keys {
            *seen.entry(k.clone()).or_default() += 1;
        }
        edges.push(e);
    }
    // "Most pages": at least 60 percent, and never fewer than three.
    let need = (pages.len() * 6).div_ceil(10).max(3);
    for (p, e) in edges.iter().enumerate() {
        for (i, t) in e {
            if seen.get(t).copied().unwrap_or(0) >= need {
                drop[p].insert(*i);
            }
        }
    }
}

/// A list marker at the start of a line: (ordered, text after the marker).
fn list_marker(text: &str) -> Option<(bool, &str)> {
    let mut chars = text.chars();
    let first = chars.next()?;
    let rest = chars.as_str();
    if matches!(
        first,
        '•' | '◦' | '▪' | '▫' | '●' | '○' | '■' | '□' | '‣' | '∙' | '·'
    ) {
        return Some((false, rest.trim_start())).filter(|(_, t)| !t.is_empty());
    }
    if matches!(first, '-' | '–' | '—' | '*') && rest.starts_with(char::is_whitespace) {
        return Some((false, rest.trim_start())).filter(|(_, t)| !t.is_empty());
    }
    let digits = text.chars().take_while(char::is_ascii_digit).count();
    if (1..=3).contains(&digits) {
        let after = &text[digits..];
        if (after.starts_with('.') || after.starts_with(')'))
            && after[1..].starts_with(char::is_whitespace)
        {
            return Some((true, after[1..].trim_start())).filter(|(_, t)| !t.is_empty());
        }
    }
    if first.is_ascii_alphabetic()
        && rest.starts_with(')')
        && rest[1..].starts_with(char::is_whitespace)
    {
        return Some((true, rest[1..].trim_start())).filter(|(_, t)| !t.is_empty());
    }
    if first == '(' {
        let inner: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        let after = &rest[inner.len()..];
        if (1..=3).contains(&inner.len())
            && (inner.chars().all(|c| c.is_ascii_digit()) || inner.len() == 1)
            && after.starts_with(')')
            && after[1..].starts_with(char::is_whitespace)
        {
            return Some((true, after[1..].trim_start())).filter(|(_, t)| !t.is_empty());
        }
    }
    None
}

/// Whether a line is set as a heading: short and clearly larger than the body.
fn is_heading(l: &Line, body: f32) -> bool {
    l.size >= body * 1.2 && l.text().chars().count() <= 100
}

/// What is being built from consecutive lines.
enum Cur {
    None,
    Para {
        text: String,
        last_y: f32,
        size: f32,
    },
    Heading {
        text: String,
        last_y: f32,
        size: f32,
        key: i32,
    },
    Item {
        ordered: bool,
        depth: usize,
        x0: f32,
        text: String,
        last_y: f32,
        size: f32,
    },
}

/// Join a following line to a running text, repairing a hyphenated break.
fn join_line(text: &mut String, next: &str) {
    let mut cs = text.chars().rev();
    let hyphenated = cs.next() == Some('-')
        && cs.next().is_some_and(char::is_alphabetic)
        && next.chars().next().is_some_and(char::is_lowercase);
    if hyphenated {
        text.pop();
    } else if !text.ends_with(' ') {
        text.push(' ');
    }
    text.push_str(next);
}

struct Builder<'a> {
    doc: &'a mut Doc,
    cur: Cur,
    /// Indents of the open list levels.
    indents: Vec<f32>,
    heading_keys: &'a [i32],
}

impl Builder<'_> {
    fn flush(&mut self) {
        match std::mem::replace(&mut self.cur, Cur::None) {
            Cur::None => {}
            Cur::Para { text, .. } => {
                self.indents.clear();
                self.doc.blocks.push(Block::Para(escape(&text)));
            }
            Cur::Heading { text, key, .. } => {
                self.indents.clear();
                let level = self
                    .heading_keys
                    .iter()
                    .position(|k| *k == key)
                    .map_or(3, |i| (i + 1).min(3));
                self.doc
                    .blocks
                    .push(Block::Heading(level as u8, escape(&text)));
            }
            Cur::Item {
                ordered,
                depth,
                text,
                ..
            } => {
                self.doc.blocks.push(Block::Item {
                    depth,
                    ordered,
                    text: escape(&text),
                });
            }
        }
    }

    fn other_block(&mut self, b: Block) {
        self.flush();
        self.indents.clear();
        self.doc.blocks.push(b);
    }

    fn item_depth(&mut self, x: f32, tol: f32) -> usize {
        while self.indents.last().is_some_and(|t| *t > x + tol) {
            self.indents.pop();
        }
        if self.indents.last().is_none_or(|t| x > *t + tol) {
            self.indents.push(x);
        }
        self.indents.len() - 1
    }

    fn line(&mut self, l: &Line, body: f32) {
        let text = l.text();
        let size = l.size;
        let key = size_key(size);
        if is_heading(l, body) {
            if let Cur::Heading {
                text: t,
                last_y,
                size: s,
                key: k,
            } = &mut self.cur
                && *k == key
                && *last_y - l.y > 0.0
                && *last_y - l.y <= 1.7 * *s
            {
                join_line(t, &text);
                *last_y = l.y;
                return;
            }
            self.flush();
            self.cur = Cur::Heading {
                text,
                last_y: l.y,
                size,
                key,
            };
            return;
        }
        if let Some((ordered, rest)) = list_marker(&text) {
            self.flush();
            let depth = self.item_depth(l.x0, body * 0.4);
            self.cur = Cur::Item {
                ordered,
                depth,
                x0: l.x0,
                text: rest.to_string(),
                last_y: l.y,
                size,
            };
            return;
        }
        match &mut self.cur {
            Cur::Para {
                text: t,
                last_y,
                size: s,
            } if *last_y - l.y > 0.0 && *last_y - l.y <= 1.7 * *s => {
                join_line(t, &text);
                *last_y = l.y;
            }
            Cur::Item {
                x0,
                text: t,
                last_y,
                size: s,
                ..
            } if *last_y - l.y > 0.0 && *last_y - l.y <= 1.7 * *s && l.x0 > *x0 + 1.0 => {
                join_line(t, &text);
                *last_y = l.y;
            }
            _ => {
                self.flush();
                self.cur = Cur::Para {
                    text,
                    last_y: l.y,
                    size,
                };
            }
        }
    }
}

/// Most columns and rows read as one table, which bounds what a sparse
/// table can allocate.
const MAX_TABLE_COLS: usize = 32;
const MAX_TABLE_ROWS: usize = 2000;

/// The rows of an aligned table starting at `start`, each cell placed under
/// the x stop of the first row, so a blank cell does not break the table.
fn table_rows(elems: &[Elem], start: usize) -> Vec<Vec<String>> {
    let Elem::Line(first) = &elems[start] else {
        return Vec::new();
    };
    let n = first.cells.len();
    // A list marker set apart from its text is not a column.
    if !(2..=MAX_TABLE_COLS).contains(&n) || is_bare_marker(&first.cells[0].text) {
        return Vec::new();
    }
    let tol = (first.size * 0.6).max(3.0);
    let row_of = |l: &Line| -> Option<Vec<String>> {
        let mut row = vec![String::new(); n];
        let mut at = 0;
        for c in &l.cells {
            let col = (at..n).find(|i| (c.x0 - first.cells[*i].x0).abs() <= tol)?;
            row[col] = escape(&c.text);
            at = col + 1;
        }
        Some(row)
    };
    let mut rows = vec![row_of(first).unwrap_or_default()];
    let mut prev_y = first.y;
    while let Some(Elem::Line(l)) = elems.get(start + rows.len()) {
        if rows.len() >= MAX_TABLE_ROWS {
            break;
        }
        let gap = prev_y - l.y;
        if l.cells.len() < 2 || gap <= 0.0 || gap > 3.0 * first.size {
            break;
        }
        let Some(row) = row_of(l) else { break };
        prev_y = l.y;
        rows.push(row);
    }
    rows
}

/// Whether a cell is only a list marker such as `•` or `1.`.
fn is_bare_marker(text: &str) -> bool {
    text.chars().count() <= 4 && list_marker(&format!("{text} x")).is_some()
}

/// Build the document model from every page.
pub(crate) fn layout(pages: &[PageData], doc: &mut Doc) {
    let body = body_size(pages);
    let page_elems: Vec<Vec<Elem>> = pages.iter().map(page_elems).collect();
    let mut drop: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); pages.len()];
    drop_headers_footers(pages, &page_elems, &mut drop);
    let heading_keys: Vec<i32> = {
        let set: BTreeSet<i32> = page_elems
            .iter()
            .enumerate()
            .flat_map(|(p, es)| es.iter().enumerate().map(move |(i, e)| (p, i, e)))
            .filter_map(|(p, i, e)| match e {
                Elem::Line(l) if is_heading(l, body) && !drop[p].contains(&i) => {
                    Some(size_key(l.size))
                }
                _ => None,
            })
            .collect();
        set.into_iter().rev().collect()
    };
    for (pi, elems) in page_elems.iter().enumerate() {
        let number = pages[pi].number;
        let mut b = Builder {
            doc,
            cur: Cur::None,
            indents: Vec::new(),
            heading_keys: &heading_keys,
        };
        let mut warned = false;
        let mut i = 0;
        while i < elems.len() {
            if drop[pi].contains(&i) {
                i += 1;
                continue;
            }
            match &elems[i] {
                Elem::Image(name) => {
                    b.other_block(Block::Raw(format!("![image]({name})")));
                    i += 1;
                }
                Elem::Line(l) => {
                    let table = table_rows(elems, i);
                    if table.len() >= 3 {
                        let rows = table.len();
                        b.other_block(Block::Table(table));
                        i += rows;
                        continue;
                    }
                    if !warned && l.cells.len() >= 2 {
                        let multi = elems[i..]
                            .iter()
                            .take_while(|e| matches!(e, Elem::Line(x) if x.cells.len() >= 2))
                            .count();
                        if multi >= 3 {
                            warned = true;
                            b.doc.warnings.push(format!(
                                "page {number}: rows that look like a table are not aligned, kept as paragraphs"
                            ));
                        }
                    }
                    b.line(l, body);
                    i += 1;
                }
            }
        }
        b.flush();
    }
}
