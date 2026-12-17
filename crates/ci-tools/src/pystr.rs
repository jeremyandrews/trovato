//! Python's string semantics, where a check ported from Python depends on them.
//!
//! The image guard was first written in Python, and its findings are defined
//! by what Python's `re`, `str.strip()`, `str.splitlines()`, `shlex.split()`
//! and `repr()` do. Rust's `regex` crate agrees with Python's `re` on every
//! ASCII character, but not on a few others: Python counts `\x1c` to `\x1f`
//! as whitespace and Rust does not, and the two disagree on which non-ASCII
//! characters are word characters (`\w`, `\b`). [`Twin`] closes that gap: it
//! carries the original text next to a scan copy of the same byte length, in
//! which every character the two engines disagree on is replaced by one Rust
//! classifies the way Python classifies the original. Patterns run on the scan
//! copy; what a finding quotes is cut from the original at the same offsets.
//!
//! One limit: the character tables are those of the `regex` crate's Unicode
//! version, where Python's are its interpreter's (15.0 on CI's 3.12, 17 on
//! 3.15). A letter added to Unicode after 15.0, next to Docker Hub text, can
//! be read differently; the Python script itself already answered
//! differently from one Python version to the next there.

use std::ops::Range;
use std::sync::LazyLock;

use regex::Regex;

/// Compiles a pattern written in this crate.
///
/// # Panics
///
/// Panics if the pattern does not compile. Every pattern is a literal in this
/// crate and the unit tests run every one, so this fires only on an edit the
/// tests catch.
#[allow(clippy::expect_used)] // A literal pattern; the unit tests run every one.
pub(crate) fn re(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a pattern literal in trovato-ci-tools compiles")
}

static PY_WORD: LazyLock<Regex> = LazyLock::new(|| re(r"^[\p{L}\p{N}_]$"));
static RUST_WORD: LazyLock<Regex> = LazyLock::new(|| re(r"^\w$"));
static NOT_PRINTABLE: LazyLock<Regex> =
    LazyLock::new(|| re(r"^[\p{Cc}\p{Cf}\p{Co}\p{Cn}\p{Zl}\p{Zp}\p{Zs}]$"));

/// Python's `str.isspace()` for one character.
pub fn is_py_space(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

/// Python's `re` word character (`\w` on a `str` pattern) for one character.
pub(crate) fn is_py_word(c: char) -> bool {
    let mut buf = [0u8; 4];
    PY_WORD.is_match(c.encode_utf8(&mut buf))
}

fn is_rust_word(c: char) -> bool {
    let mut buf = [0u8; 4];
    RUST_WORD.is_match(c.encode_utf8(&mut buf))
}

/// The character the scan copy carries in place of `c`: `c` itself unless
/// Python and Rust classify it differently, else a stand in of the same UTF-8
/// length that Rust classifies as Python classifies `c`.
fn scan_char(c: char) -> char {
    if c.is_ascii() {
        // A vertical tab, not a space: Rust counts it as whitespace too, and no
        // pattern or split here names it literally, where some name a space.
        return if is_py_space(c) && !c.is_whitespace() {
            '\x0b'
        } else {
            c
        };
    }
    if c.is_whitespace() {
        return c;
    }
    let py = is_py_word(c);
    if py == is_rust_word(c) {
        return c;
    }
    match (py, c.len_utf8()) {
        (true, 2) => '\u{e9}',
        (true, 3) => '\u{3042}',
        (true, _) => '\u{10000}',
        (false, 2) => '\u{a1}',
        (false, 3) => '\u{2026}',
        (false, _) => '\u{1f600}',
    }
}

/// A string and its scan copy: equal byte lengths, equal char boundaries.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Twin {
    /// The text as written.
    pub o: String,
    /// The text patterns run on (see the module docs).
    pub s: String,
}

impl Twin {
    /// The twin of `text`.
    pub fn new(text: &str) -> Self {
        Twin {
            o: text.to_string(),
            s: text.chars().map(scan_char).collect(),
        }
    }

    /// The bytes `r` of both copies; `r` comes from a match on the scan copy.
    pub fn slice(&self, r: Range<usize>) -> Twin {
        Twin {
            o: self.o[r.clone()].to_string(),
            s: self.s[r].to_string(),
        }
    }

    /// Appends `other` to both copies.
    pub fn push(&mut self, other: &Twin) {
        self.o.push_str(&other.o);
        self.s.push_str(&other.s);
    }

    /// Appends ASCII text that needs no scan copy of its own.
    pub fn push_str(&mut self, ascii: &str) {
        self.o.push_str(ascii);
        self.s.push_str(ascii);
    }

    /// Python's `str.strip()`.
    pub fn strip(&self) -> Twin {
        let start = self.s.len() - self.s.trim_start().len();
        let end = self.s.trim_end().len().max(start);
        self.slice(start..end)
    }

    /// Python's `str.rstrip()`.
    pub fn rstrip(&self) -> Twin {
        self.slice(0..self.s.trim_end().len())
    }

    /// Python's `str.split()` with no argument.
    pub fn split_whitespace(&self) -> Vec<Twin> {
        let mut out = Vec::new();
        let mut start = None;
        for (i, c) in self.s.char_indices() {
            match (c.is_whitespace(), start) {
                (true, Some(st)) => {
                    out.push(self.slice(st..i));
                    start = None;
                }
                (false, None) => start = Some(i),
                _ => {}
            }
        }
        if let Some(st) = start {
            out.push(self.slice(st..self.s.len()));
        }
        out
    }

    /// Python's `str.splitlines()`, each line its own twin.
    pub fn lines(text: &str) -> Vec<Twin> {
        splitlines(text).into_iter().map(Twin::new).collect()
    }
}

/// Python's `str.splitlines()`: breaks at `\n`, `\r`, `\r\n`, `\v`, `\f`,
/// `\x1c`, `\x1d`, `\x1e`, `\x85`, `\u2028` and `\u2029`, and keeps no empty
/// last line.
pub fn splitlines(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let is_break = matches!(
            c,
            '\n' | '\r'
                | '\x0b'
                | '\x0c'
                | '\x1c'
                | '\x1d'
                | '\x1e'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if !is_break {
            continue;
        }
        out.push(&text[start..i]);
        let mut next = i + c.len_utf8();
        if c == '\r' && chars.peek().map(|&(_, n)| n) == Some('\n') {
            chars.next();
            next += 1;
        }
        start = next;
    }
    if start < text.len() {
        out.push(&text[start..]);
    }
    out
}

/// Python's `str.strip(chars)` for a set of characters.
pub fn strip_chars<'a>(s: &'a str, chars: &[char]) -> &'a str {
    s.trim_matches(|c| chars.contains(&c))
}

/// Python's `repr()` of a `str`.
pub fn repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            ' ' => out.push(' '),
            c if !c.is_ascii() || (c as u32) < 0x20 || c == '\x7f' => {
                let mut buf = [0u8; 4];
                if NOT_PRINTABLE.is_match(c.encode_utf8(&mut buf)) {
                    let n = c as u32;
                    if n < 0x100 {
                        out.push_str(&format!("\\x{n:02x}"));
                    } else if n < 0x10000 {
                        out.push_str(&format!("\\u{n:04x}"));
                    } else {
                        out.push_str(&format!("\\U{n:08x}"));
                    }
                } else {
                    out.push(c);
                }
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

static SHLEX_UNSAFE: LazyLock<Regex> = LazyLock::new(|| re(r"[^A-Za-z0-9_@%+=:,./-]"));

/// Python's `shlex.quote()`: the word as it is when no shell would change
/// it, else in single quotes.
pub fn shlex_quote(s: &str) -> String {
    if s.is_empty() {
        return "''".to_string();
    }
    if !SHLEX_UNSAFE.is_match(s) {
        return s.to_string();
    }
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

/// Python's `shlex.join()`.
pub fn shlex_join<S: AsRef<str>>(words: &[S]) -> String {
    words
        .iter()
        .map(|w| shlex_quote(w.as_ref()))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Why [`shlex_split`] gave up, as Python's `shlex` words it.
#[derive(Debug, PartialEq, Eq)]
pub enum ShlexError {
    /// A quote was opened and never closed.
    NoClosingQuotation,
    /// The text ended in a lone backslash.
    NoEscapedCharacter,
}

/// Python's `shlex.split(s, posix=True)`: words split at spaces, tabs,
/// carriage returns and newlines, with POSIX quoting and backslash escapes,
/// and no comments.
pub fn shlex_split(input: &str) -> Result<Vec<String>, ShlexError> {
    #[derive(Clone, Copy, PartialEq)]
    enum State {
        Space,
        Word,
        Quote(char),
        Escape,
    }
    let ws = |c: char| matches!(c, ' ' | '\t' | '\r' | '\n');
    let mut words = Vec::new();
    let mut token = String::new();
    let mut quoted = false;
    let mut state = State::Space;
    // The state an escape returns to: Word, or the double quote it is in.
    let mut escaped_from = State::Word;
    let mut chars = input.chars();
    loop {
        let next = chars.next();
        match state {
            State::Space | State::Word => match next {
                None => {
                    if state == State::Word || quoted {
                        words.push(std::mem::take(&mut token));
                    }
                    return Ok(words);
                }
                Some(c) if ws(c) => {
                    if !token.is_empty() || quoted {
                        words.push(std::mem::take(&mut token));
                        quoted = false;
                    }
                    state = State::Space;
                }
                Some(c @ ('\'' | '"')) => state = State::Quote(c),
                Some('\\') => {
                    escaped_from = State::Word;
                    state = State::Escape;
                }
                Some(c) => {
                    token.push(c);
                    state = State::Word;
                }
            },
            State::Quote(q) => {
                quoted = true;
                match next {
                    None => return Err(ShlexError::NoClosingQuotation),
                    Some(c) if c == q => state = State::Word,
                    Some('\\') if q == '"' => {
                        escaped_from = state;
                        state = State::Escape;
                    }
                    Some(c) => token.push(c),
                }
            }
            State::Escape => {
                let Some(c) = next else {
                    return Err(ShlexError::NoEscapedCharacter);
                };
                if let State::Quote(q) = escaped_from
                    && c != '\\'
                    && c != q
                {
                    token.push('\\');
                }
                token.push(c);
                state = escaped_from;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn split(s: &str) -> Vec<String> {
        shlex_split(s).unwrap_or_else(|e| panic!("{s:?}: {e:?}"))
    }

    #[test]
    fn shlex_matches_python() {
        assert_eq!(split("a b  c"), ["a", "b", "c"]);
        assert_eq!(split("a '' b"), ["a", "", "b"]);
        assert_eq!(split(r#"-v "$X":/x"#), ["-v", "$X:/x"]);
        assert_eq!(split(r#"a"b c"d"#), ["ab cd"]);
        assert_eq!(split(r#""a\"b\\c\d""#), [r#"a"b\c\d"#]);
        assert_eq!(split(r"'a\b'"), [r"a\b"]);
        assert_eq!(split(r"a\ b"), ["a b"]);
        assert_eq!(split(""), Vec::<String>::new());
        assert_eq!(split("  "), Vec::<String>::new());
        assert_eq!(split("\"\""), [""]);
        assert_eq!(shlex_split("'a"), Err(ShlexError::NoClosingQuotation));
        assert_eq!(shlex_split("a\\"), Err(ShlexError::NoEscapedCharacter));
    }

    #[test]
    fn repr_matches_python() {
        assert_eq!(repr("redis:7"), "'redis:7'");
        assert_eq!(repr("it's"), "\"it's\"");
        assert_eq!(repr("'\""), "'\\'\"'");
        assert_eq!(repr("a\\b\tc"), "'a\\\\b\\tc'");
        assert_eq!(repr("\x1f\u{a0}é\u{200b}"), "'\\x1f\\xa0é\\u200b'");
    }

    #[test]
    fn splitlines_matches_python() {
        assert_eq!(
            splitlines("a\r\nb\rc\nd\x0be\u{2028}f\n"),
            ["a", "b", "c", "d", "e", "f"]
        );
        assert_eq!(splitlines("a\n\nb"), ["a", "", "b"]);
        assert_eq!(splitlines(""), Vec::<&str>::new());
    }

    #[test]
    fn the_scan_copy_classifies_as_python_does() {
        // A combining mark is a word character to Rust but not to Python; a
        // superscript two is the other way round; \x1f is space to Python.
        let t = Twin::new("a\u{301}\u{b2}\x1f");
        assert_eq!(t.o.len(), t.s.len());
        assert_eq!(t.s, "a\u{a1}\u{e9}\x0b");
        assert_eq!(Twin::new(" x\x1f").strip().o, "x");
    }
}
