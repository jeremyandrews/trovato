//! Rust source, lexed just enough: comments removed, literals blanked, and
//! every item found with its span.
//!
//! This is the line and brace reading the flake gate has always done, not a
//! parser: `syn` is in the lock file, but it refuses a file that does not
//! parse and knows nothing of the lines a doc comment or an attribute adds to
//! an item, where this reading answers for any text and its spans are the
//! lines the gate compares with a diff.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::LazyLock;

use regex::Regex;

use crate::pystr::{is_py_space, re};

/// A test attribute: `#[test]`, `#[tokio::test]`, any path ending in `test`.
static TEST_ATTR: LazyLock<Regex> =
    LazyLock::new(|| re(r"#\s*\[\s*(?:[A-Za-z_][A-Za-z0-9_]*\s*::\s*)*test\b"));
static IGNORE_ATTR: LazyLock<Regex> = LazyLock::new(|| re(r"#\s*\[\s*ignore\b"));
/// `#[cfg(test)]`.
pub(crate) static CFG_TEST_ATTR: LazyLock<Regex> =
    LazyLock::new(|| re(r"#\s*\[\s*cfg\s*\(\s*test\s*\)\s*\]"));
static ITEM_RE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"\b(fn|struct|enum|union|trait|impl|mod|const|static|type)\b|\bmacro_rules\s*!")
});
/// An identifier as the gate reads one: ASCII only.
pub(crate) const IDENT: &str = r"[A-Za-z_][A-Za-z0-9_]*";
pub(crate) static IDENT_RE: LazyLock<Regex> = LazyLock::new(|| re(IDENT));
static ITEM_NAME_RE: LazyLock<Regex> = LazyLock::new(|| re(&format!(r"^\s*(?:mut\s+)?({IDENT})")));
static GENERICS: LazyLock<Regex> = LazyLock::new(|| re(r"<[^<>{}]*>"));

/// Python's `str.isalnum()` or `_`, the test before a raw or byte string
/// prefix.
fn word_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `src` with comments and the contents of string and char literals replaced
/// by spaces, newlines kept, so line numbers still hold and every brace left
/// is a real one. With `keep_strings`, only the comments go.
pub fn code_only(src: &str, keep_strings: bool) -> String {
    let s: Vec<char> = src.chars().collect();
    let n = s.len();
    let mut out = s.clone();
    let blank = |out: &mut Vec<char>, a: usize, b: usize| {
        for c in out.iter_mut().take(b.min(n)).skip(a) {
            if *c != '\n' {
                *c = ' ';
            }
        }
    };
    let starts = |at: usize, pat: &str| -> bool {
        pat.chars()
            .enumerate()
            .all(|(d, p)| at + d < n && s[at + d] == p)
    };
    let find = |from: usize, pat: &[char]| -> Option<usize> {
        if pat.is_empty() {
            return Some(from.min(n));
        }
        (from..n).find(|&k| k + pat.len() <= n && s[k..k + pat.len()] == *pat)
    };
    let mut i = 0;
    while i < n {
        let c = s[i];
        if c == '/' && i + 1 < n && s[i + 1] == '/' {
            let j = find(i, &['\n']).unwrap_or(n);
            blank(&mut out, i, j);
            i = j;
            continue;
        }
        if c == '/' && i + 1 < n && s[i + 1] == '*' {
            let (mut depth, mut j) = (1, i + 2);
            while j < n && depth > 0 {
                if starts(j, "/*") {
                    depth += 1;
                    j += 2;
                } else if starts(j, "*/") {
                    depth -= 1;
                    j += 2;
                } else {
                    j += 1;
                }
            }
            blank(&mut out, i, j);
            i = j;
            continue;
        }
        // Raw strings: r"..", r#".."#, br#".."#, cr"..".
        if let Some((hashes, open_end)) = raw_open(&s, i)
            && (i == 0 || !word_char(s[i - 1]))
        {
            let mut close = vec!['"'];
            close.extend(std::iter::repeat_n('#', hashes));
            let j = find(open_end, &close).map_or(n, |j| j + close.len());
            if !keep_strings && j >= close.len() {
                blank(&mut out, open_end, j - close.len());
            }
            i = j;
            continue;
        }
        if c == '"'
            || ((c == 'b' || c == 'c')
                && i + 1 < n
                && s[i + 1] == '"'
                && (i == 0 || !word_char(s[i - 1])))
        {
            let start = i + if c == '"' { 1 } else { 2 };
            let mut j = start;
            while j < n && s[j] != '"' {
                j += if s[j] == '\\' { 2 } else { 1 };
            }
            if !keep_strings {
                blank(&mut out, start, j);
            }
            i = j + 1;
            continue;
        }
        if c == '\''
            && let Some(end) = char_literal_end(&s, i)
        {
            if !keep_strings {
                blank(&mut out, i + 1, end - 1);
            }
            i = end;
            continue;
        }
        i += 1;
    }
    out.into_iter().collect()
}

/// `(?:b|c)?r(#*)"` at `i`: the number of `#` and the end of the match.
fn raw_open(s: &[char], i: usize) -> Option<(usize, usize)> {
    let mut k = i;
    if k < s.len() && (s[k] == 'b' || s[k] == 'c') {
        k += 1;
    }
    let try_at = |mut k: usize| -> Option<(usize, usize)> {
        if k >= s.len() || s[k] != 'r' {
            return None;
        }
        k += 1;
        let h0 = k;
        while k < s.len() && s[k] == '#' {
            k += 1;
        }
        if k < s.len() && s[k] == '"' {
            Some((k - h0, k + 1))
        } else {
            None
        }
    };
    // The optional prefix is tried first, then without it, as a regex would.
    try_at(k).or_else(|| if k != i { try_at(i) } else { None })
}

/// A char literal at `i` (`'x'`, `'\n'`, `'\u{1F600}'`, `'\''`): the end of
/// the match, by `'(?:\\(?:u\{[0-9A-Fa-f]{1,6}\}|x[0-9A-Fa-f]{2}|.)|[^\\'\n])'`
/// with its backtracking. `None` for a lifetime.
fn char_literal_end(s: &[char], i: usize) -> Option<usize> {
    let n = s.len();
    let at = |k: usize| if k < n { Some(s[k]) } else { None };
    let close = |k: usize| {
        if at(k) == Some('\'') {
            Some(k + 1)
        } else {
            None
        }
    };
    match at(i + 1)? {
        '\\' => {
            let k = i + 2;
            // \u{...}
            if at(k) == Some('u') && at(k + 1) == Some('{') {
                let mut m = k + 2;
                while m < n && m - (k + 2) < 6 && s[m].is_ascii_hexdigit() {
                    m += 1;
                }
                let digits = m - (k + 2);
                // A regex tries every count of digits from the most down.
                for d in (1..=digits).rev() {
                    let end = k + 2 + d;
                    if at(end) == Some('}')
                        && let Some(e) = close(end + 1)
                    {
                        return Some(e);
                    }
                }
            }
            // \xHH
            if at(k) == Some('x')
                && at(k + 1).is_some_and(|c| c.is_ascii_hexdigit())
                && at(k + 2).is_some_and(|c| c.is_ascii_hexdigit())
                && let Some(e) = close(k + 3)
            {
                return Some(e);
            }
            // \. (any character but a newline)
            match at(k) {
                Some(c) if c != '\n' => close(k + 1),
                _ => None,
            }
        }
        '\'' | '\n' => None,
        _ => close(i + 2),
    }
}

/// One item of a source file and its lines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Item {
    /// `fn`, `struct`, `impl`, `mod`, `macro_rules`, ...
    pub kind: String,
    /// Its name (for an `impl`, the type it is for).
    pub name: String,
    /// The first attribute or modifier line, 1-based.
    pub start_line: usize,
    /// The closing brace or semicolon line.
    pub end_line: usize,
    /// A function with a test attribute.
    pub is_test: bool,
    /// `#[ignore]` among its attributes.
    pub ignored: bool,
    /// `#[cfg(test)]` among its attributes.
    pub cfg_test: bool,
}

impl Item {
    /// Whether line `n` is inside the item.
    pub fn holds(&self, n: usize) -> bool {
        self.start_line <= n && n <= self.end_line
    }

    /// Its span, for the innermost of several.
    pub fn span(&self) -> usize {
        self.end_line - self.start_line
    }
}

/// The 1-based line of byte `pos`, given the byte offsets of line starts.
fn line_of(offsets: &[usize], pos: usize) -> usize {
    offsets.partition_point(|&o| o <= pos)
}

/// Every item in the file with its span, nested ones included.
pub fn parse_items(src: &str) -> Vec<Item> {
    let code = code_only(src, false);
    let b = code.as_bytes();
    let len = b.len();
    let mut offsets = vec![0];
    offsets.extend(
        b.iter()
            .enumerate()
            .filter(|(_, c)| **c == b'\n')
            .map(|(k, _)| k + 1),
    );
    let mut items = Vec::new();
    for m in ITEM_RE.captures_iter(&code) {
        let Some(whole) = m.get(0) else { continue };
        let kw = m.get(1).map_or("macro_rules", |g| g.as_str());
        let (mstart, mend) = (whole.start(), whole.end());
        let name = if kw == "impl" {
            // `impl<T> Trait<T> for Type<T> where ... {`: the last path before
            // `{` names it, after `for` when there is one.
            let Some(head_end) = code[mend..].find('{').map(|x| x + mend) else {
                continue;
            };
            if code[mend..].find(';').is_some_and(|s| s + mend < head_end) {
                continue;
            }
            let head = GENERICS.replace_all(&code[mend..head_end], " ");
            let head = GENERICS.replace_all(&head, " ");
            let head = head.split(" where ").next().unwrap_or("");
            let part = head.split(" for ").last().unwrap_or("");
            IDENT_RE
                .find_iter(part)
                .last()
                .map_or_else(|| "impl".to_string(), |x| x.as_str().to_string())
        } else {
            // `fn(` types, `impl Trait` in a position, `type` in a generic, ...
            let Some(nm) = ITEM_NAME_RE.captures(&code[mend..]) else {
                continue;
            };
            let name = nm.get(1).map_or("", |g| g.as_str()).to_string();
            if (kw == "const" || kw == "static")
                && matches!(name.as_str(), "fn" | "unsafe" | "async" | "extern")
            {
                continue; // `const fn`: the `fn` match makes the item
            }
            name
        };
        // The body: the first `{` or `;` at paren and bracket depth 0.
        let mut j = mend;
        let mut depth: i64 = 0;
        let mut body: Option<usize> = None;
        while j < len {
            let ch = b[j];
            if ch == b'(' || ch == b'[' {
                depth += 1;
            } else if ch == b')' || ch == b']' {
                depth -= 1;
            } else if depth <= 0 && ((ch == b';' && kw != "macro_rules") || ch == b'{') {
                body = Some(j);
                break;
            } else if depth <= 0 && ch == b'=' && matches!(kw, "const" | "static" | "type") {
                // A const's value may hold braces; it ends at the `;` outside them.
                let (mut k, mut d): (usize, i64) = (j, 0);
                while k < len {
                    match b[k] {
                        b'{' | b'(' | b'[' => d += 1,
                        b'}' | b')' | b']' => d -= 1,
                        b';' if d <= 0 => break,
                        _ => {}
                    }
                    k += 1;
                }
                body = Some(k);
                break;
            }
            j += 1;
        }
        let Some(body) = body.filter(|&x| x < len) else {
            continue;
        };
        let end = if b[body] == b'{' {
            let (mut d, mut k) = (0i64, body);
            while k < len {
                if b[k] == b'{' {
                    d += 1;
                } else if b[k] == b'}' {
                    d -= 1;
                    if d == 0 {
                        break;
                    }
                }
                k += 1;
            }
            k
        } else {
            body
        };
        // The prelude: attributes and modifiers since the previous `}`, `;`
        // or `{` (the end of the item before, or the block this one opens
        // in), from its first token.
        let mut p = mstart;
        while p > 0 && !matches!(b[p - 1], b'}' | b';' | b'{') {
            p -= 1;
        }
        let mut q = p;
        for c in code[p..mstart].chars() {
            if !is_py_space(c) {
                break;
            }
            q += c.len_utf8();
        }
        let prelude = &code[q..mstart];
        items.push(Item {
            kind: kw.to_string(),
            name,
            start_line: line_of(&offsets, q),
            end_line: line_of(&offsets, end),
            is_test: kw == "fn" && TEST_ATTR.is_match(prelude),
            ignored: IGNORE_ATTR.is_match(prelude),
            cfg_test: CFG_TEST_ATTR.is_match(prelude),
        });
    }
    items
}

/// The innermost item holding line `n` (the first of the shortest).
pub fn innermost<'a>(items: impl IntoIterator<Item = &'a Item>, n: usize) -> Option<&'a Item> {
    let mut best: Option<&Item> = None;
    for it in items {
        if it.holds(n) && best.is_none_or(|b| it.span() < b.span()) {
            best = Some(it);
        }
    }
    best
}

/// A file's text as Python's `Path.read_text(errors="replace")` gives it:
/// bytes that are not UTF-8 replaced, and `\r\n` and `\r` read as `\n`.
pub fn read_text(p: &Path) -> std::io::Result<String> {
    let bytes = std::fs::read(p)?;
    Ok(universal_newlines(&String::from_utf8_lossy(&bytes)))
}

/// `\r\n` and `\r` as `\n`, as Python's text mode reads them.
pub fn universal_newlines(s: &str) -> String {
    if s.contains('\r') {
        s.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        s.to_string()
    }
}

/// The source files of one repository, each read and lexed once, and the
/// answers that need a file's neighbours.
pub struct Sources {
    root: PathBuf,
    lexed: RefCell<HashMap<PathBuf, Rc<String>>>,
    declared: RefCell<HashMap<String, Declared>>,
}

/// How a `src/` file's parent declares it: see [`Sources::declared_test_module`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Declared {
    /// Under `#[cfg(test)]`.
    pub cfg_test: bool,
    /// For a file a `#[path]` attribute names: the file that declares it and
    /// the module name it has there.
    pub by_path: Option<(String, String)>,
}

impl Sources {
    /// The sources under `root`.
    pub fn new(root: &Path) -> Self {
        Sources {
            root: root.to_path_buf(),
            lexed: RefCell::new(HashMap::new()),
            declared: RefCell::new(HashMap::new()),
        }
    }

    /// The repository root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// A file's code with its strings kept, read and lexed once; an
    /// unreadable file is empty.
    fn lexed(&self, p: &Path) -> Rc<String> {
        if let Some(t) = self.lexed.borrow().get(p) {
            return t.clone();
        }
        let t = Rc::new(code_only(&read_text(p).unwrap_or_default(), true));
        self.lexed.borrow_mut().insert(p.to_path_buf(), t.clone());
        t
    }

    /// Whether a `src/` file (`path`, from the root) is a module its parent
    /// declares under `#[cfg(test)]`, and, for a file a `#[path]` attribute
    /// names, the module path it really has (`stage/plan_tests.rs` is
    /// `stage::plan::tests`).
    pub fn declared_test_module(&self, path: &str) -> Declared {
        if let Some(d) = self.declared.borrow().get(path) {
            return d.clone();
        }
        let d = self.find_declaration(path);
        self.declared
            .borrow_mut()
            .insert(path.to_string(), d.clone());
        d
    }

    fn find_declaration(&self, path: &str) -> Declared {
        let p = self.root.join(path);
        let name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (stem, _) = crate::paths::stem_suffix(&name);
        let Some(dir) = p.parent() else {
            return Declared::default();
        };
        let attr = r"(?:#\s*\[[^\]]*\]\s*)*";
        let by_path = re(&format!(
            r#"((?:{attr}))#\s*\[\s*path\s*=\s*"{}"\s*\]\s*({attr})(?:pub(?:\([^)]*\))?\s+)?mod\s+({IDENT})\s*;"#,
            regex::escape(&name)
        ));
        for cand in crate::paths::glob_name(dir, |n| n.ends_with(".rs")) {
            if cand == p {
                continue;
            }
            let text = self.lexed(&cand);
            if !text.contains(&name) {
                continue;
            }
            if let Some(m) = by_path.captures(&text) {
                let declared_in = cand
                    .strip_prefix(&self.root)
                    .map(|r| r.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let attrs = format!(
                    "{}{}",
                    m.get(1).map_or("", |g| g.as_str()),
                    m.get(2).map_or("", |g| g.as_str())
                );
                return Declared {
                    cfg_test: CFG_TEST_ATTR.is_match(&attrs),
                    by_path: Some((declared_in, m.get(3).map_or("", |g| g.as_str()).to_string())),
                };
            }
        }
        // The ordinary parent: lib.rs or main.rs beside it, `<dir>.rs` or
        // `<dir>/mod.rs` above it.
        let dir_name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (dir_stem, _) = crate::paths::stem_suffix(&dir_name);
        let mut parents = vec![dir.join("lib.rs"), dir.join("main.rs"), dir.join("mod.rs")];
        if let Some(up) = dir.parent() {
            parents.push(up.join(format!("{dir_stem}.rs")));
        }
        let decl = re(&format!(
            r"({attr})(?:pub(?:\([^)]*\))?\s+)?mod\s+{}\s*;",
            regex::escape(stem)
        ));
        for par in parents {
            if par == p || !par.is_file() {
                continue;
            }
            let text = self.lexed(&par);
            if let Some(m) = decl.captures(&text) {
                return Declared {
                    cfg_test: CFG_TEST_ATTR.is_match(m.get(1).map_or("", |g| g.as_str())),
                    by_path: None,
                };
            }
        }
        Declared::default()
    }
}
