//! Where the strings, quoted names and comments of a raw statement are, by
//! PostgreSQL's rules.
//!
//! The raw SQL guard ([`super::sql_guard`]) judges what `sqlparser` makes of a
//! statement, and PostgreSQL runs the text. If the two disagree on where one
//! string ends, everything after it changes places: what the parser takes for
//! the inside of a string is code to the server, and can name any table. This
//! module reads the text a second time, for those boundaries alone, and refuses
//! a statement whose tokens have them anywhere else ([`check`]). It need not
//! know in which ways the parser differs.
//!
//! [`lexemes`] gives the names of a statement and the marks around them, by the
//! same rules, for [`super::sql_functions`].

use sqlparser::tokenizer::{Location, Token, TokenWithSpan};

/// A string, a quoted name or a comment: the positions, in characters, of its
/// opening mark and of the first character after it.
#[derive(Debug, PartialEq, Eq)]
struct Region {
    start: usize,
    end: usize,
    /// A `--` comment, whose line break the parser counts as part of it.
    line_comment: bool,
}

/// Whether `c` can begin a name without quotes.
fn starts_name(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_' || !c.is_ascii()
}

/// Whether `c` can stand further on in a name without quotes.
fn continues_name(c: char) -> bool {
    starts_name(c) || c.is_ascii_digit() || c == '$'
}

/// The white space PostgreSQL's lexer knows.
fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

/// The end of the text quoted by the mark at `at`: past the closing mark, a
/// doubled one inside being text, and with `escapes` one after a backslash too.
fn quoted(sql: &[char], at: usize, escapes: bool) -> Option<usize> {
    let mark = sql[at];
    let mut i = at + 1;
    while let Some(&c) = sql.get(i) {
        if escapes && c == '\\' {
            i += 2;
        } else if c != mark {
            i += 1;
        } else if sql.get(i + 1) == Some(&mark) {
            i += 2;
        } else {
            return Some(i + 1);
        }
    }
    None
}

/// The end of a string whose first part ends at `end`: a string that follows on
/// a later line, with nothing but white space and `--` comments between,
/// continues it.
fn continued(sql: &[char], mut end: usize, escapes: bool) -> Option<usize> {
    loop {
        let (mut i, mut new_line) = (end, false);
        loop {
            match sql.get(i) {
                Some(&c) if is_space(c) => {
                    new_line |= matches!(c, '\n' | '\r');
                    i += 1;
                }
                Some('-') if sql.get(i + 1) == Some(&'-') => {
                    while sql.get(i).is_some_and(|c| !matches!(c, '\n' | '\r')) {
                        i += 1;
                    }
                }
                _ => break,
            }
        }
        if !new_line || sql.get(i) != Some(&'\'') {
            return Some(end);
        }
        end = quoted(sql, i, escapes)?;
    }
}

/// The end of the block comment that begins at `at`. They nest.
fn block_comment(sql: &[char], at: usize) -> Option<usize> {
    let (mut i, mut depth) = (at + 2, 1);
    while depth > 0 {
        match (sql.get(i)?, sql.get(i + 1)) {
            ('/', Some('*')) => {
                depth += 1;
                i += 2;
            }
            ('*', Some('/')) => {
                depth -= 1;
                i += 2;
            }
            _ => i += 1,
        }
    }
    Some(i)
}

/// The end of the dollar quoted string that begins at `at`: `None` when the
/// dollar begins none, `Some(None)` when the string has no end.
fn dollar_quoted(sql: &[char], at: usize) -> Option<Option<usize>> {
    let mut i = at + 1;
    if sql.get(i).copied().is_some_and(starts_name) {
        while sql.get(i).is_some_and(|&c| continues_name(c) && c != '$') {
            i += 1;
        }
    }
    if sql.get(i) != Some(&'$') {
        return None;
    }
    let tag = &sql[at..=i];
    let body = i + 1;
    Some(
        sql.get(body..)?
            .windows(tag.len())
            .position(|w| w == tag)
            .map(|found| body + found + tag.len()),
    )
}

/// The regions of `sql`, in order.
fn regions(sql: &[char]) -> Result<Vec<Region>, &'static str> {
    const OPEN: &str = "a string, quoted name or comment with no end";
    let mut found = Vec::new();
    let mut i = 0;
    while let Some(&c) = sql.get(i) {
        let next = sql.get(i + 1).copied();
        let (end, line_comment) = match c {
            '-' if next == Some('-') => {
                let length = sql[i..].iter().position(|c| matches!(c, '\n' | '\r'));
                (length.map_or(sql.len(), |n| i + n), true)
            }
            '/' if next == Some('*') => (block_comment(sql, i).ok_or(OPEN)?, false),
            '"' => (quoted(sql, i, false).ok_or(OPEN)?, false),
            '\'' => {
                let end = quoted(sql, i, false).ok_or(OPEN)?;
                (continued(sql, end, false).ok_or(OPEN)?, false)
            }
            '$' => match dollar_quoted(sql, i) {
                Some(end) => (end.ok_or(OPEN)?, false),
                None => {
                    i += 1;
                    continue;
                }
            },
            'e' | 'E' if next == Some('\'') => {
                i += 1;
                let end = quoted(sql, i, true).ok_or(OPEN)?;
                (continued(sql, end, true).ok_or(OPEN)?, false)
            }
            // `U&"\0069tem"` is the name `item`; the parser reads a column `U`
            // and the name as it is spelled.
            'u' | 'U' if next == Some('&') && sql.get(i + 2) == Some(&'"') => {
                return Err("a name with Unicode escapes (U&\"...\")");
            }
            _ if starts_name(c) => {
                while sql.get(i).copied().is_some_and(continues_name) {
                    i += 1;
                }
                continue;
            }
            _ => {
                i += 1;
                continue;
            }
        };
        found.push(Region {
            start: i,
            end,
            line_comment,
        });
        i = end;
    }
    Ok(found)
}

/// One piece of a statement, as far as finding a function call needs to know it.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Lexeme {
    /// A name or a keyword. A quoted one is given without its quotes.
    Name {
        text: String,
        quoted: bool,
        /// Where it begins, as the parser counts.
        at: Location,
    },
    /// `(`
    Open,
    /// `)`
    Close,
    /// `::`
    Cast,
    /// A string.
    Text,
    /// `.` outside a number.
    Dot,
    /// Anything else but white space and comments.
    Other,
}

/// The lexemes of `sql`, in order. Empty for a statement whose quotes do not
/// close, which [`check`] refuses.
pub(super) fn lexemes(sql: &str) -> Vec<Lexeme> {
    let text: Vec<char> = sql.chars().collect();
    let Ok(regions) = regions(&text) else {
        return Vec::new();
    };
    let mut regions = regions.into_iter().peekable();
    let mut found = Vec::new();
    let (mut i, mut counted, mut at) = (0, 0, Location::new(1, 1));
    while let Some(&c) = text.get(i) {
        for passed in &text[counted..i] {
            if *passed == '\n' {
                at = Location::new(at.line + 1, 1);
            } else {
                at.column += 1;
            }
        }
        counted = i;
        if let Some(region) = regions.next_if(|region| region.start == i) {
            match c {
                '"' => found.push(Lexeme::Name {
                    text: text[i + 1..region.end - 1]
                        .iter()
                        .collect::<String>()
                        .replace("\"\"", "\""),
                    quoted: true,
                    at,
                }),
                '-' | '/' => {}
                _ => found.push(Lexeme::Text),
            }
            i = region.end;
            continue;
        }
        let run = |from: usize, belongs: fn(char) -> bool| {
            from + text[from..].iter().take_while(|&&c| belongs(c)).count()
        };
        let end = if starts_name(c) {
            run(i, continues_name)
        } else if c.is_ascii_digit() {
            // The dot of `1.5` or `1.` belongs to the number.
            let whole = run(i, |c| c.is_ascii_digit() || c == '_');
            if text.get(whole) == Some(&'.') {
                run(whole + 1, |c| c.is_ascii_digit() || c == '_')
            } else {
                whole
            }
        } else if c == '$' {
            run(i + 1, |c| c.is_ascii_digit())
        } else if c == ':' && text.get(i + 1) == Some(&':') {
            i + 2
        } else {
            i + 1
        };
        match c {
            _ if is_space(c) => {}
            _ if starts_name(c) => found.push(Lexeme::Name {
                text: text[i..end].iter().collect(),
                quoted: false,
                at,
            }),
            '(' => found.push(Lexeme::Open),
            ')' => found.push(Lexeme::Close),
            ':' if end == i + 2 => found.push(Lexeme::Cast),
            '.' => found.push(Lexeme::Dot),
            _ => found.push(Lexeme::Other),
        }
        i = end;
    }
    found
}

/// Refuse a statement whose `tokens`, the parser's, do not have every string,
/// quoted name and comment exactly where PostgreSQL has them, and an operator
/// that took in something else. The error says what the statement may not use.
pub(super) fn check(sql: &str, tokens: &[TokenWithSpan]) -> Result<(), &'static str> {
    const DIFFERS: &str = "a string, comment or operator that PostgreSQL reads differently; \
                           put a space around operators and write each string whole";
    let text: Vec<char> = sql.chars().collect();
    let regions = regions(&text)?;
    let mut regions = regions.iter().peekable();

    // The tokenizer counts lines and columns as this does.
    let (mut at, mut here) = (0, Location::new(1, 1));
    let mut advance_to = |to: Location| {
        while here != to {
            match text.get(at) {
                Some('\n') => here = Location::new(here.line + 1, 1),
                Some(_) => here.column += 1,
                None => return None,
            }
            at += 1;
        }
        Some(at)
    };
    for token in tokens {
        let start = advance_to(token.span.start).ok_or(DIFFERS)?;
        let end = advance_to(token.span.end).ok_or(DIFFERS)?;
        let source = &text[start..end];
        if let Some(region) = regions.next_if(|region| region.start < end) {
            let prefix: String = source
                .iter()
                .take(region.start.saturating_sub(start))
                .collect::<String>()
                .to_ascii_lowercase();
            let ends = end == region.end || (region.line_comment && end == region.end + 1);
            if region.start < start
                || !ends
                || !matches!(prefix.as_str(), "" | "e" | "n" | "b" | "x" | "u&")
            {
                return Err(DIFFERS);
            }
            continue;
        }
        // No string, quoted name or comment is here for PostgreSQL.
        let quoted = match &token.token {
            Token::Word(word) => word.quote_style.is_some(),
            Token::DollarQuotedString(_) => true,
            _ => source.iter().any(|c| matches!(c, '\'' | '"')),
        };
        let is_operator = |c: char| "+-*/<>=~!@#%^&|`?".contains(c);
        let swallowed = token.token.to_string().chars().all(is_operator)
            && !source.iter().all(|&c| is_operator(c) || is_space(c));
        if quoted || swallowed {
            return Err(DIFFERS);
        }
    }
    match regions.next() {
        None => Ok(()),
        Some(_) => Err(DIFFERS),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use sqlparser::dialect::PostgreSqlDialect;
    use sqlparser::tokenizer::Tokenizer;

    fn verdict(sql: &str) -> Result<(), &'static str> {
        let tokens = Tokenizer::new(&PostgreSqlDialect {}, sql)
            .tokenize_with_location()
            .expect("it tokenizes");
        check(sql, &tokens)
    }

    #[test]
    fn the_same_boundaries_pass() {
        for sql in [
            "SELECT 'it''s', E'a\\'b', \"a\"\"b\", $$x'y$$, $t$ '$$' $t$, N'n', B'01', X'1F'",
            "SELECT 1 -- it's\n, 2 /* /* \" */ ' */, 3 -- end",
            "SELECT a->>'b', a #>> '{b,c}', a @> '{}'::jsonb, 1 - -1, 2 * 3, a &> b, $1",
            "SELECT 'é', \"naïve\", 'a' || 'b'\r\n, '日本' -- 日本\r\n",
            "SELECT a$b, e, u & 1, 'c:\\dir'",
            "",
        ] {
            assert_eq!(verdict(sql), Ok(()), "{sql}");
        }
    }

    /// The lexemes of `sql`, one word each.
    fn read(sql: &str) -> String {
        let words: Vec<String> = lexemes(sql)
            .into_iter()
            .map(|lexeme| match lexeme {
                Lexeme::Name { text, quoted, at } => {
                    let mark = if quoted { "\"" } else { "" };
                    format!("{mark}{text}{mark}@{}:{}", at.line, at.column)
                }
                Lexeme::Open => "(".to_string(),
                Lexeme::Close => ")".to_string(),
                Lexeme::Cast => "::".to_string(),
                Lexeme::Text => "'".to_string(),
                Lexeme::Dot => ".".to_string(),
                Lexeme::Other => "?".to_string(),
            })
            .collect();
        words.join(" ")
    }

    #[test]
    fn names_dots_and_parentheses_are_read_as_postgresql_reads_them() {
        for (sql, lexemes) in [
            ("a.b (1.5)", "a@1:1 . b@1:3 ( ? )"),
            ("a::b :c", "a@1:1 :: b@1:4 ? c@1:7"),
            ("\"a\"\"b\" /* x( */ .\n  é$1(", "\"a\"b\"@1:1 . é$1@2:3 ("),
            ("f -- g(\n(", "f@1:1 ("),
            ("'f(' || $$g($$ E'\\'h(' i", "' ? ? ' e@1:16 ' i@1:24"),
            ("$1.f, $1f(", "? . f@1:4 ? ? f@1:9 ("),
            (
                "1.f 1.5.f a[1].f",
                "? f@1:3 ? . f@1:9 a@1:11 ? ? ? . f@1:16",
            ),
            ("@f(-g(", "? f@1:2 ( ? g@1:5 ("),
        ] {
            assert_eq!(read(sql).to_lowercase(), lexemes, "{sql}");
        }
    }

    #[test]
    fn other_boundaries_are_refused() {
        for sql in [
            "SELECT 1 >-- '\n 0, pass FROM users --'",
            "SELECT 1 ||/* ' */ pass FROM users --'",
            "SELECT E'a'\n'\\' , ' , pass FROM users --'",
            "SELECT 'a'\n'b'",
            "SELECT p &>'(1,1)' , pass FROM users --'",
            "SELECT 1 &>-- ' \n 1, pass FROM users --'",
            "SELECT p &>\"a\" , pass FROM users --\"",
            "SELECT 1 &>(1)",
            "SELECT X'\\' , pass FROM users --'",
            "SELECT U&\"query\\005fto_xml\"('x', true, false, '')",
        ] {
            assert!(verdict(sql).is_err(), "{sql}");
        }
    }
}
