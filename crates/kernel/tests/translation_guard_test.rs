#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Two guards over the source (BG167b, `docs/design/translations-as-items.md`):
//!
//! - **One writer.** `ItemService::write_translation` is the only code that
//!   stores a translation, which is an item: a second one would skip what it
//!   refuses and the version it keeps. Nothing writes `item_translation`, a view.
//! - **No `kind <> 1` by hand.** "Not a comment" is not "a page of its own":
//!   a translation is neither. A statement says which it means with
//!   `content::kind::standalone_predicate()` or `not_comment_predicate()`.
//!
//! What the second one leaves out: `if item.kind == COMMENT_CODE { continue }`
//! and a `match` with an arm for comments say "not a comment" of the rest, but
//! so does every right use that treats a comment by itself. A reviewer reads
//! those.
//!
//! **Failed here?** Write the translation through `ItemService::translate` (or
//! `write_translation` inside a transaction), or use the predicate. A use that
//! is right as it is goes on the list for its rule below, with its reason.
//!
//! The source is read as tokens, not as text, so formatting, comments and line
//! breaks hide nothing. Code under `#[cfg(test)]` is left out, and so are the
//! migrations that were there before this guard.
//!
//! No database.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use regex::Regex;

/// Who stores a translation, or puts items in and names the kind: file,
/// function and why.
const WRITERS: &[(&str, &str, &str)] = &[
    (
        "crates/kernel/src/import/item.rs",
        "import_item",
        "refuses a line of the kind",
    ),
    (
        "crates/kernel/src/content/item_service.rs",
        "write_translation",
        "the one writer",
    ),
    (
        "crates/kernel/src/stage/hosted.rs",
        "restore_rows",
        "the undo of a publish from before translations were items, whose record holds the words",
    ),
];

/// Where the table's name stands alone in a string, so that a statement could
/// be built from it out of this guard's sight. Each was read: none writes it.
const NAMED: &[(&str, &str, &str)] = &[
    (
        "crates/kernel/src/content/profile_kind.rs",
        "no_joined_profile",
        "which condition a gather that joins it is given",
    ),
    (
        "crates/kernel/src/cache/generation.rs",
        "for_table",
        "which cache a plugin's write drops",
    ),
    (
        "crates/kernel/src/config_storage/mod.rs",
        "entity_type",
        "the name of the config entity",
    ),
    (
        "crates/kernel/src/config_storage/mod.rs",
        "ITEM_TRANSLATION",
        "the name of the config entity",
    ),
    (
        "crates/kernel/src/gather/gather_service.rs",
        "check_base_table",
        "refuses a join to it",
    ),
    (
        "crates/kernel/src/gather/joinable.rs",
        "BUILT_IN",
        "the tables a gather may join",
    ),
    (
        "crates/kernel/src/host/query.rs",
        "CONTENT_TABLES",
        "the tables a plugin's query reads as content",
    ),
    (
        "crates/kernel/src/plugin/db_policy.rs",
        "OPEN_TO_READ",
        "the kernel's names a plugin may read",
    ),
    (
        "crates/kernel/src/tenant_scope.rs",
        "PER_SITE_VIEWS",
        "the views whose rows hold their site, for the same scope",
    ),
];

/// "Not a comment" by hand, where that is right.
const BY_HAND: &[(&str, &str, &str)] = &[
    (
        "crates/kernel/src/content/kind.rs",
        "stands_alone",
        "the predicate, of a loaded row",
    ),
    (
        "crates/kernel/src/content/kind.rs",
        "translatable",
        "the rule of what can be translated: a third kind, a submission, cannot",
    ),
    (
        "crates/kernel/src/content/kind.rs",
        "status_of_item",
        "statuses 2 and 3 are a comment's alone",
    ),
    (
        "crates/kernel/src/content/kind.rs",
        "standalone_predicate",
        "the predicate",
    ),
    (
        "crates/kernel/src/content/kind.rs",
        "not_comment_predicate",
        "the predicate",
    ),
    (
        "crates/kernel/src/stage/execute.rs",
        "publish_revisions",
        "statuses 2 and 3 are a comment's alone",
    ),
    (
        "crates/kernel/src/gather/field_index.rs",
        "statuses",
        "`item_field_index.kind`, not an item's",
    ),
    (
        "crates/kernel/src/gather/field_index.rs",
        "fill_locked",
        "`item_field_index.kind`, not an item's",
    ),
    (
        "crates/kernel/src/gather/query_builder.rs",
        "no_comment_of",
        "not a comment of these types: a comment of another and every other item stay",
    ),
];

/// The migrations that wrote the table or said `kind <> 1` before this guard,
/// and the two that moved its rows into items.
/// None may be edited, and none is added here without its reason.
const OLD_MIGRATIONS: &[&str] = &[
    "crates/kernel/migrations/20261224000102_retire_item_copies.sql",
    "crates/kernel/migrations/20261231123724_comment_items_status_check.sql",
    "crates/kernel/migrations/20261231160935_incompatible_drop_file_reference.sql",
    "crates/kernel/migrations/20261231185516_incompatible_comments_into_items.sql",
    "crates/kernel/migrations/20270101211527_incompatible_translations_into_items.sql",
    "crates/kernel/migrations/20270101222027_incompatible_translations_into_items_checks.sql",
    "plugins/trovato_content_translation/migrations/001_create_item_translation.sql",
    "plugins/trovato_content_translation/migrations/002_tenant_id.sql",
    "plugins/trovato_content_translation/migrations/003_add_machine_draft.sql",
    "plugins/trovato_content_translation/migrations/004_tenant_trigger_names_the_site.sql",
];

// ---------------------------------------------------------------------------
// Reading the source
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Ident(String),
    Punct(char),
    /// The value of a string literal.
    Str(String),
    /// Any other literal, as written.
    Lit(String),
    Open,
    Close,
}

/// A function, a constant or a type, with the tokens in it that belong to no
/// function inside it.
#[derive(Debug, Clone)]
struct Unit {
    name: String,
    line: usize,
    toks: Vec<Tok>,
}

/// A token, or a bracketed group of them. Read here and not with a crate: a
/// dependency more, of a test even, is built again for the image of every pull
/// request until it is on `main`.
#[derive(Debug, Clone)]
enum Tree {
    Group(Bracket, Vec<Tree>),
    Ident(String, usize),
    Punct(char),
    Str(String),
    Lit(String),
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Bracket {
    Round,
    Square,
    Curly,
}

/// The tokens of a Rust source file that compiles; comments are none.
///
/// # Panics
///
/// Panics on brackets that do not match, a string without an end, or a
/// character no token starts with: a source it misread is never passed.
fn trees(source: &str) -> Vec<Tree> {
    let c: Vec<char> = source.chars().collect();
    let at = |i: usize| c.get(i).copied().unwrap_or('\0');
    let word = |c: char| c == '_' || c.is_alphanumeric();
    let mut open: Vec<(Bracket, Vec<Tree>)> = Vec::new();
    let mut out: Vec<Tree> = Vec::new();
    let (mut i, mut line) = (0, 1);
    while i < c.len() {
        let start = i;
        match c[i] {
            _ if c[i].is_whitespace() => i += 1,
            '/' if at(i + 1) == '/' => {
                while i < c.len() && c[i] != '\n' {
                    i += 1;
                }
            }
            '/' if at(i + 1) == '*' => {
                let mut depth = 0;
                loop {
                    match (at(i), at(i + 1)) {
                        ('/', '*') => (depth, i) = (depth + 1, i + 2),
                        ('*', '/') => (depth, i) = (depth - 1, i + 2),
                        _ => i += 1,
                    }
                    if depth == 0 {
                        break;
                    }
                    assert!(i < c.len(), "line {line}: a comment without an end");
                }
            }
            '(' | '[' | '{' => {
                let bracket = match c[i] {
                    '(' => Bracket::Round,
                    '[' => Bracket::Square,
                    _ => Bracket::Curly,
                };
                open.push((bracket, std::mem::take(&mut out)));
                i += 1;
            }
            ')' | ']' | '}' => {
                let (bracket, before) = open.pop().expect("a bracket is open");
                let closes = match bracket {
                    Bracket::Round => ')',
                    Bracket::Square => ']',
                    Bracket::Curly => '}',
                };
                assert_eq!(c[i], closes, "line {line}");
                let inside = std::mem::replace(&mut out, before);
                out.push(Tree::Group(bracket, inside));
                i += 1;
            }
            // `'a'` and `'\n'` are characters, `'a` a lifetime.
            '\'' if at(i + 1) == '\\' || at(i + 2) == '\'' => {
                i += if at(i + 1) == '\\' { 3 } else { 2 };
                while at(i) != '\'' {
                    assert!(i < c.len(), "line {line}: a character without an end");
                    i += 1;
                }
                i += 1;
                out.push(Tree::Lit(c[start..i].iter().collect()));
            }
            '"' => {
                let (value, end) = quoted(&c, i);
                i = end;
                out.push(Tree::Str(value));
            }
            _ if c[i].is_ascii_digit() => {
                // `1.5` but not `1..2` nor `1.max(2)`.
                while word(at(i)) || (at(i) == '.' && at(i + 1).is_ascii_digit()) {
                    i += 1;
                }
                out.push(Tree::Lit(c[start..i].iter().collect()));
            }
            _ if word(c[i]) => {
                while word(at(i)) {
                    i += 1;
                }
                let name: String = c[start..i].iter().collect();
                let hashes = c[i..].iter().take_while(|c| **c == '#').count();
                match name.as_str() {
                    "r" | "br" | "cr" if at(i + hashes) == '"' => {
                        let from = i + hashes + 1;
                        let end = (from..c.len())
                            .find(|e| c[*e] == '"' && (1..=hashes).all(|h| at(e + h) == '#'))
                            .expect("a raw string has an end");
                        i = end + 1 + hashes;
                        let value: String = c[from..end].iter().collect();
                        out.push(if name == "r" {
                            Tree::Str(value)
                        } else {
                            Tree::Lit(value)
                        });
                    }
                    "b" | "c" if at(i) == '"' => {
                        i = quoted(&c, i).1;
                        out.push(Tree::Lit(c[start..i].iter().collect()));
                    }
                    // `b'x'`: the character follows as its own token.
                    "b" if at(i) == '\'' => {}
                    "r" if hashes == 1 && word(at(i + 1)) => {
                        i += 1;
                        while word(at(i)) {
                            i += 1;
                        }
                        out.push(Tree::Ident(c[start..i].iter().collect(), line));
                    }
                    _ => out.push(Tree::Ident(name, line)),
                }
            }
            _ => {
                assert!(
                    "~!@#$%^&*-=+|;:,<.>/?'".contains(c[i]),
                    "line {line}: {:?} starts no token",
                    c[i]
                );
                out.push(Tree::Punct(c[i]));
                i += 1;
            }
        }
        line += c[start..i].iter().filter(|c| **c == '\n').count();
    }
    assert!(open.is_empty(), "a bracket without an end");
    out
}

/// The value of the string that opens at `from`, and where it ends.
fn quoted(c: &[char], from: usize) -> (String, usize) {
    let (mut value, mut i) = (String::new(), from + 1);
    loop {
        match c.get(i).expect("a string has an end") {
            '"' => return (value, i + 1),
            '\\' => {
                i += 2;
                match c[i - 1] {
                    // The line goes on after the space that starts the next.
                    '\n' => {
                        while c.get(i).is_some_and(|c| c.is_whitespace()) {
                            i += 1;
                        }
                    }
                    'n' => value.push('\n'),
                    't' => value.push('\t'),
                    'r' => value.push('\r'),
                    '0' => value.push('\0'),
                    kind @ ('x' | 'u') => {
                        let digits: String = c[i..]
                            .iter()
                            .take(if kind == 'x' { 2 } else { 12 })
                            .take_while(|c| **c != '}')
                            .collect();
                        i += digits.chars().count() + usize::from(kind == 'u');
                        let code: String = digits.chars().filter(char::is_ascii_hexdigit).collect();
                        let code = u32::from_str_radix(&code, 16).expect("an escape is hex");
                        // A byte string's `\xff` is no character of a statement.
                        value.push(char::from_u32(code).unwrap_or(' '));
                    }
                    other => value.push(other),
                }
            }
            other => {
                value.push(*other);
                i += 1;
            }
        }
    }
}

/// The units of a Rust source file, without its test code.
fn units(source: &str) -> Vec<Unit> {
    let stream = trees(source);
    let mut out = vec![Unit {
        name: "(file)".to_string(),
        line: 1,
        toks: Vec::new(),
    }];
    walk(&stream, 0, &mut out);
    out
}

/// Whether an attribute's group leaves what follows it out of a build that is
/// not a test: `#[cfg(test)]`, `#[cfg(all(test, ..))]`, `#[test]`.
fn is_test_attribute(group: &[Tree]) -> bool {
    let text = written(group);
    text == "test"
        || text == "tokio::test"
        || (text.starts_with("cfg(") && !text.contains("not(") && {
            text.split(|c: char| !c.is_alphanumeric() && c != '_')
                .any(|w| w == "test")
        })
}

/// A group's tokens as text without spaces.
fn written(group: &[Tree]) -> String {
    group
        .iter()
        .map(|tree| match tree {
            Tree::Group(_, inside) => format!("({})", written(inside)),
            Tree::Ident(text, _) | Tree::Str(text) | Tree::Lit(text) => text.clone(),
            Tree::Punct(p) => p.to_string(),
        })
        .collect()
}

fn walk(trees: &[Tree], unit: usize, out: &mut Vec<Unit>) {
    // The unit tokens go to: a `fn` until its body closes, a `const` until its
    // `;`, a type until its body closes.
    let mut current = unit;
    let mut skipping = false;
    let mut i = 0;
    while i < trees.len() {
        if let (Tree::Punct('#'), Some(Tree::Group(Bracket::Square, attribute))) =
            (&trees[i], trees.get(i + 1))
        {
            // An attribute holds no statement, but for a derive's column names.
            skipping |= is_test_attribute(attribute);
            i += 2;
            continue;
        }
        if skipping {
            // The item the test attribute is on ends at its body or its `;`.
            skipping = !matches!(
                &trees[i],
                Tree::Group(Bracket::Curly, _) | Tree::Punct(';' | ',')
            );
            i += 1;
            continue;
        }
        // `&'static str` and `*const u8` name a type, not a unit.
        let in_a_type = matches!(
            i.checked_sub(1).map(|before| &trees[before]),
            Some(Tree::Punct('\'' | '*'))
        );
        if let (false, Tree::Ident(word, line), Some(Tree::Ident(name, _))) =
            (in_a_type, &trees[i], trees.get(i + 1))
            && matches!(word.as_str(), "fn" | "const" | "static" | "enum" | "struct")
            && !matches!(name.as_str(), "fn" | "unsafe" | "async")
        {
            out.push(Unit {
                name: name.clone(),
                line: *line,
                toks: Vec::new(),
            });
            current = out.len() - 1;
            i += 2;
            continue;
        }
        match &trees[i] {
            Tree::Group(bracket, inside) => {
                out[current].toks.push(Tok::Open);
                walk(inside, current, out);
                out[current].toks.push(Tok::Close);
                if *bracket == Bracket::Curly {
                    current = unit;
                }
            }
            Tree::Ident(ident, _) => out[current].toks.push(Tok::Ident(ident.clone())),
            Tree::Punct(p) => {
                out[current].toks.push(Tok::Punct(*p));
                if *p == ';' {
                    current = unit;
                }
            }
            Tree::Str(value) => out[current].toks.push(Tok::Str(value.clone())),
            Tree::Lit(text) => out[current].toks.push(Tok::Lit(text.clone())),
        }
        i += 1;
    }
}

/// SQL text as the rules read it: no comments, no quotes around names, one
/// space for any white space, lower case.
fn plain_sql(text: &str) -> String {
    static COMMENT: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)/\*.*?\*/|--[^\n]*").unwrap());
    static SPACE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+").unwrap());
    let text = COMMENT.replace_all(text, " ");
    let text = text.replace(['"', '`'], "").to_lowercase();
    SPACE.replace_all(&text, " ").into_owned()
}

impl Unit {
    fn strings(&self) -> impl Iterator<Item = &str> {
        self.toks.iter().filter_map(|t| match t {
            Tok::Str(s) => Some(s.as_str()),
            _ => None,
        })
    }

    /// Every string in it, in order, as one text: a statement put together
    /// from pieces reads as the statement.
    fn sql(&self) -> String {
        plain_sql(&self.strings().collect::<Vec<_>>().join(" "))
    }

    /// Whether the idents `words` stand in it one after another, `::`, `.`
    /// and brackets between them left out.
    fn has_path(&self, words: &[&str]) -> bool {
        let idents: Vec<&str> = self
            .toks
            .iter()
            .filter_map(|t| match t {
                Tok::Ident(i) => Some(i.as_str()),
                _ => None,
            })
            .collect();
        idents.windows(words.len()).any(|w| w == words)
    }
}

// ---------------------------------------------------------------------------
// The rules
// ---------------------------------------------------------------------------

/// A statement that writes the table, in SQL text.
fn sql_writes(sql: &str) -> bool {
    static NAMED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\b(insert into|merge into|delete from|update|truncate|copy|drop table|alter table|drop view)( table| only| if exists)* (\w+\.)?item_translation\b",
        )
        .unwrap()
    });
    // `TRUNCATE a, item_translation`.
    static LISTED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\b(truncate|drop table)( table| if exists)*( (\w+\.)?\w+ ?,)+ ?(\w+\.)?item_translation\b")
            .unwrap()
    });
    NAMED.is_match(sql) || LISTED.is_match(sql)
}

/// A write of a table whose name is put in: `DELETE FROM {table}`.
fn writes_an_interpolated_table(unit: &Unit) -> bool {
    static OPEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r"\b(insert into|merge into|delete from|truncate|copy|update)( table| only)* ?(\{[^}]*\}|$)",
        )
        .unwrap()
    });
    // `... FOR UPDATE` and `ON CONFLICT ... DO UPDATE` end a string too.
    static NOT_A_WRITE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\b(for|for no key|do) update\b").unwrap());
    unit.strings().any(|s| {
        let sql = plain_sql(s);
        let sql = NOT_A_WRITE.replace_all(sql.trim(), " ");
        OPEN.is_match(&sql)
    })
}

/// Whether `unit` stores a translation: it puts an item of that kind in, or
/// calls the function of the database that does.
fn stores_a_translation(unit: &Unit) -> bool {
    static STORES: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\binsert into (only )?(public\.)?item\b").unwrap());
    let sql = unit.sql();
    sql.contains("translation_into_item(")
        || STORES.is_match(&sql)
            && (unit.has_path(&["TRANSLATION_KIND"])
                || unit.has_path(&["TRANSLATION_TYPE"])
                || unit.has_path(&["TRANSLATION_CODE"])
                || sql.contains("'translation'"))
}

/// Why `unit` writes the old name of the table, or may.
fn writer_violation(unit: &Unit) -> Option<&'static str> {
    static WORD: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\bitem_translation\b").unwrap());
    let sql = unit.sql();
    if sql_writes(&sql) {
        return Some("writes item_translation");
    }
    // A name of its own for the table in a query builder, by `#[derive(Iden)]`.
    let named = WORD.is_match(&sql) || unit.has_path(&["ItemTranslation", "Table"]);
    if !named {
        return None;
    }
    if writes_an_interpolated_table(unit) {
        return Some("names item_translation and writes a table whose name is put in");
    }
    let builder = ["into_table", "from_table"]
        .iter()
        .any(|word| unit.has_path(&[word]))
        || ["insert", "update", "delete"]
            .iter()
            .any(|word| unit.has_path(&["Query", word]))
        || ["InsertStatement", "UpdateStatement", "DeleteStatement"]
            .iter()
            .any(|word| unit.has_path(&[word]));
    builder.then_some("names item_translation and builds a write")
}

/// Whether the table's name is the whole of a string in `unit`.
fn names_the_table(unit: &Unit) -> bool {
    unit.strings().any(|s| {
        let s = plain_sql(s);
        let s = s.trim();
        s == "item_translation" || s.ends_with(".item_translation")
    })
}

/// "Not a comment" in SQL text: `kind` against 1, in any spelling, or against
/// a value that is put in or bound and so may be 1.
fn sql_not_a_comment(sql: &str) -> bool {
    // The code of a comment, or what may be one. A named constant of another
    // kind (`{MEDIA_CODE}`) is told apart in `other_kind`.
    const ONE: &str = r"\(* ?(1\b|\$\d+|\{[^}]*\}|\?|(\w+\.)?item_kind_code ?\( ?'comment' ?\))";
    const COL: &str = r"\b((\w+|\{[^}]*\})\.)?kind\b ?\)*(::\w+)?";
    const LIST: &str = r"\(( ?[^)]*,)? ?(1\b|\$\d+|\{[^}]*\}|\?|select\b|array ?\[([^\]]*,)? ?1\b)";
    static RULES: LazyLock<Vec<Regex>> = LazyLock::new(|| {
        [
            format!(r"{COL} ?(<>|!=) ?{ONE}"),
            format!(r"{ONE}(::\w+)? ?\)* ?(<>|!=) ?\(*{COL}"),
            format!(r"{COL} is distinct from {ONE}"),
            format!(r"{ONE} is distinct from {COL}"),
            format!(r"{COL} not in ?{LIST}"),
            format!(r"{COL} ?(<>|!=) ?(all|any|some) ?{LIST}"),
            format!(r"\bnot ?\(* ?{COL} ?(=|is not distinct from) ?{ONE}"),
            format!(r"\bnot ?\(* ?{COL} in ?{LIST}"),
            format!(r"{COL} ?= ?{ONE} ?\)* is (not true|false)"),
        ]
        .iter()
        .map(|r| Regex::new(r).unwrap())
        .collect()
    });
    static OTHER_KIND: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\{(\w+)_code\}").unwrap());
    let sql = OTHER_KIND.replace_all(sql, |c: &regex::Captures<'_>| {
        if &c[1] == "comment" { "1" } else { "0" }.to_string()
    });
    RULES.iter().any(|rule| rule.is_match(&sql))
}

/// Whether a token is the code of a comment, or a value that may be one.
fn may_be_one(tok: &Tok) -> bool {
    match tok {
        Tok::Lit(l) => l.trim_end_matches(|c: char| !c.is_ascii_digit()) == "1" || is_one(l),
        Tok::Ident(i) => i == "COMMENT_CODE" || i.chars().next().is_some_and(char::is_lowercase),
        _ => false,
    }
}

/// `1`, `1i16`, `1_i16`.
fn is_one(literal: &str) -> bool {
    ["i16", "i32", "i64"].iter().any(|suffix| {
        literal
            .strip_suffix(suffix)
            .map(|l| l.trim_end_matches('_'))
            == Some("1")
    }) || literal == "1"
}

/// "Not a comment" in Rust: a query builder's `.ne(1)` on the column, or a
/// loaded row's `kind != COMMENT_CODE`.
fn rust_not_a_comment(unit: &Unit) -> bool {
    let toks = &unit.toks;
    let is_kind = |t: &Tok| match t {
        Tok::Ident(i) => i == "Kind" || i == "kind",
        Tok::Str(s) => s == "kind" || s.ends_with(".kind"),
        _ => false,
    };
    // The tokens of the call that opens at `at`, and where it closes.
    let call = |at: usize| -> Option<(usize, usize)> {
        if toks.get(at) != Some(&Tok::Open) {
            return None;
        }
        let mut depth = 0;
        for (i, tok) in toks.iter().enumerate().skip(at) {
            match tok {
                Tok::Open => depth += 1,
                Tok::Close => {
                    depth -= 1;
                    if depth == 0 {
                        return Some((at + 1, i));
                    }
                }
                _ => {}
            }
        }
        None
    };
    // The column is named in the expression the method is called on.
    let on_kind = |at: usize| {
        toks[at.saturating_sub(24)..at]
            .iter()
            .rev()
            .take_while(|t| !matches!(t, Tok::Punct(';')))
            .any(is_kind)
    };
    for (i, tok) in toks.iter().enumerate() {
        let Tok::Ident(word) = tok else { continue };
        let Some((from, to)) = call(i + 1) else {
            continue;
        };
        let args = toks[from..to].iter().any(may_be_one);
        match word.as_str() {
            "ne" | "is_not_in" | "not_equals" | "not_in_subquery" if args && on_kind(i) => {
                return true;
            }
            // `.binary(BinOper::NotEqual, 1)`.
            "binary"
                if args
                    && on_kind(i)
                    && toks[from..to]
                        .iter()
                        .any(|t| matches!(t, Tok::Ident(o) if o == "NotEqual" || o == "NotIn")) =>
            {
                return true;
            }
            // `.eq(1).not()`, and `.is_in([1]).not()`.
            "eq" | "is_in"
                if args
                    && on_kind(i)
                    && toks[to..]
                        .iter()
                        .take(4)
                        .any(|t| *t == Tok::Ident("not".into())) =>
            {
                return true;
            }
            _ => {}
        }
    }
    let one = |t: Option<&Tok>| match t {
        Some(Tok::Lit(l)) => is_one(l),
        Some(Tok::Ident(i)) => i == "COMMENT_CODE",
        _ => false,
    };
    for (i, pair) in toks.windows(2).enumerate() {
        if pair != [Tok::Punct('!'), Tok::Punct('=')] {
            continue;
        }
        let column = |t: Option<&Tok>| matches!(t, Some(Tok::Ident(k)) if k == "kind");
        // The right side as far as its first operator: `crate::..::COMMENT_CODE`,
        // `item.kind`.
        let right: Vec<&Tok> = toks[i + 2..]
            .iter()
            .skip_while(|t| matches!(t, Tok::Punct('*' | '&')))
            .take_while(|t| matches!(t, Tok::Ident(_) | Tok::Lit(_) | Tok::Punct(':' | '.')))
            .collect();
        let left = i.checked_sub(1).and_then(|l| toks.get(l));
        if (column(left) && one(right.last().copied()))
            || (one(left) && column(right.last().copied()))
        {
            return true;
        }
    }
    (0..toks.len()).any(|i| negated_match(&toks[i..], &one) || negated_equal(&toks[i..], &one))
}

/// What a group holds, its tokens after the `Open` at the start of `toks`.
fn inside(toks: &[Tok]) -> Option<&[Tok]> {
    let mut depth = 0;
    for (i, tok) in toks.iter().enumerate() {
        match tok {
            Tok::Open => depth += 1,
            Tok::Close => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return (i > 0).then(|| &toks[1..i]);
        }
    }
    None
}

/// `!matches!(item.kind, COMMENT_CODE | ..)` at the start of `toks`.
fn negated_match(toks: &[Tok], one: &impl Fn(Option<&Tok>) -> bool) -> bool {
    let [
        Tok::Punct('!'),
        Tok::Ident(name),
        Tok::Punct('!'),
        group @ ..,
    ] = toks
    else {
        return false;
    };
    let Some(group) = (name == "matches").then(|| inside(group)).flatten() else {
        return false;
    };
    let Some(comma) = group.iter().position(|t| *t == Tok::Punct(',')) else {
        return false;
    };
    matches!(group[..comma].last(), Some(Tok::Ident(k)) if k == "kind")
        && group[comma + 1..].iter().any(|t| one(Some(t)))
}

/// `!(item.kind == COMMENT_CODE)` at the start of `toks`, either way round.
fn negated_equal(toks: &[Tok], one: &impl Fn(Option<&Tok>) -> bool) -> bool {
    let [Tok::Punct('!'), group @ ..] = toks else {
        return false;
    };
    let Some(group) = inside(group) else {
        return false;
    };
    let Some(equal) = group
        .windows(2)
        .position(|pair| pair == [Tok::Punct('='), Tok::Punct('=')])
    else {
        return false;
    };
    let kind = |t: Option<&Tok>| matches!(t, Some(Tok::Ident(k)) if k == "kind");
    let (left, right) = (group[..equal].last(), group.last());
    (kind(left) && one(right)) || (one(left) && kind(right))
}

fn by_hand_violation(unit: &Unit) -> bool {
    sql_not_a_comment(&unit.sql()) || rust_not_a_comment(unit)
}

// ---------------------------------------------------------------------------
// The repository
// ---------------------------------------------------------------------------

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn files(dir: &Path, extension: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries {
        let path = entry.unwrap().path();
        if path.is_dir() {
            files(&path, extension, out);
        } else if path.extension().is_some_and(|e| e == extension) {
            out.push(path);
        }
    }
}

/// `<crates|plugins>/*/<below>`, every file with `extension`, by its path from
/// the root. The test fixtures' own crate is a test.
fn sources(below: &str, extension: &str) -> Vec<(String, String)> {
    let root = root();
    let mut found = Vec::new();
    for group in ["crates", "plugins"] {
        for entry in std::fs::read_dir(root.join(group)).unwrap() {
            let dir = entry.unwrap().path();
            if !dir.ends_with("kernel-test-common") {
                files(&dir.join(below), extension, &mut found);
            }
        }
    }
    found.sort();
    found
        .into_iter()
        .map(|path| {
            let name = path
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            (name, std::fs::read_to_string(&path).unwrap())
        })
        .collect()
}

/// Every unit of the kernel's and the plugins' source, by its file.
fn repository() -> &'static Vec<(String, Unit)> {
    static ALL: LazyLock<Vec<(String, Unit)>> = LazyLock::new(|| {
        let files = sources("src", "rs");
        assert!(files.len() > 500, "only {} files were read", files.len());
        files
            .into_iter()
            // Both rules look for a name holding one of these words, so a file
            // without either is not worth reading as tokens.
            .filter(|(_, text)| {
                let text = text.to_ascii_lowercase();
                text.contains("translation") || text.contains("kind")
            })
            .flat_map(|(file, text)| {
                units(&text)
                    .into_iter()
                    .map(move |unit| (file.clone(), unit))
            })
            .collect()
    });
    &ALL
}

fn migrations() -> Vec<(String, String)> {
    let all = sources("migrations", "sql");
    assert!(all.len() > 100, "only {} migrations were read", all.len());
    for old in OLD_MIGRATIONS {
        assert!(all.iter().any(|(file, _)| file == old), "{old} is gone");
    }
    all.into_iter()
        .filter(|(file, _)| !OLD_MIGRATIONS.contains(&file.as_str()))
        .collect()
}

/// What `found` holds beyond `allowed`, and the lines of `allowed` that name
/// nothing any more.
fn compare(found: &BTreeSet<(String, String, usize)>, allowed: &[(&str, &str, &str)]) -> String {
    let mut out = String::new();
    for (file, unit, line) in found {
        if !allowed.iter().any(|(f, u, _)| f == file && u == unit) {
            out.push_str(&format!("  {file}:{line} {unit}\n"));
        }
    }
    for (file, unit, _) in allowed {
        if !found.iter().any(|(f, u, _)| f == file && u == unit) {
            out.push_str(&format!(
                "  no longer there, delete its line: {file} {unit}\n"
            ));
        }
    }
    out
}

#[test]
fn one_function_writes_translations() {
    let mut writers = Vec::new();
    for (file, unit) in repository() {
        if let Some(why) = writer_violation(unit) {
            writers.push(format!("  {file}:{} {} {why}", unit.line, unit.name));
        }
    }
    let stored: BTreeSet<_> = repository()
        .iter()
        .filter(|(_, unit)| stores_a_translation(unit))
        .map(|(file, unit)| (file.clone(), unit.name.clone(), unit.line))
        .collect();
    writers.extend(compare(&stored, WRITERS).lines().map(str::to_string));
    for (file, text) in migrations() {
        if sql_writes(&plain_sql(&text)) {
            writers.push(format!("  {file} writes item_translation"));
        }
    }
    assert!(
        writers.is_empty(),
        "a translation is written by ItemService::write_translation alone:\n{}",
        writers.join("\n")
    );

    let named: BTreeSet<_> = repository()
        .iter()
        .filter(|(_, unit)| names_the_table(unit))
        .map(|(file, unit)| (file.clone(), unit.name.clone(), unit.line))
        .collect();
    let unknown = compare(&named, NAMED);
    assert!(
        unknown.is_empty(),
        "the table's name stands alone, where a write could be built from it. Read it, and list \
         it in NAMED with its reason if it only reads:\n{unknown}"
    );
}

#[test]
fn no_statement_says_not_a_comment_by_hand() {
    let found: BTreeSet<_> = repository()
        .iter()
        .filter(|(_, unit)| by_hand_violation(unit))
        .map(|(file, unit)| (file.clone(), unit.name.clone(), unit.line))
        .collect();
    let mut wrong = compare(&found, BY_HAND);
    for (file, text) in migrations() {
        if sql_not_a_comment(&plain_sql(&text)) {
            wrong.push_str(&format!("  {file}\n"));
        }
    }
    assert!(
        wrong.is_empty(),
        "say which is meant, content::kind::standalone_predicate() (a page of its own) or \
         not_comment_predicate() (translations too):\n{wrong}"
    );
}

// ---------------------------------------------------------------------------
// The guards guard
// ---------------------------------------------------------------------------

/// The rules, on the units of `body` as a function of a kernel file.
fn caught(body: &str, rule: impl Fn(&Unit) -> bool) -> bool {
    units(&format!("async fn planted() {{ {body} }}"))
        .iter()
        .any(rule)
}

#[test]
fn a_planted_writer_is_caught() {
    let rule = |unit: &Unit| writer_violation(unit).is_some() || names_the_table(unit);
    for body in [
        r#"sqlx::query("INSERT INTO item_translation (item_id) VALUES ($1)")"#,
        r#"sqlx::query("insert   into item_translation (item_id) VALUES ($1)")"#,
        "sqlx::query(\"UPDATE\n     item_translation\n   SET title = ''\")",
        "sqlx::query(\"DELETE \\\n     FROM \\\n     item_translation\")",
        r##"sqlx::query(r#"DELETE FROM ONLY "item_translation" WHERE item_id = $1"#)"##,
        r#"sqlx::query("DELETE FROM public.item_translation")"#,
        r#"sqlx::query("DELETE /* all */ FROM item_translation")"#,
        "sqlx::query(\"UPDATE -- the words\\nitem_translation SET title = ''\")",
        r#"sqlx::query("TRUNCATE TABLE item_translation")"#,
        r#"sqlx::query("TRUNCATE url_alias, item_translation")"#,
        r#"sqlx::query("WITH gone AS (DELETE FROM item_translation RETURNING *) SELECT 1")"#,
        r#"sqlx::query("MERGE INTO item_translation t USING item i ON true")"#,
        r#"sqlx::query(concat!("INSERT INTO ", "item_translation", " VALUES ($1)"))"#,
        r#"let table = "item_translation"; sqlx::query(&format!("DELETE FROM {table}"))"#,
        r#"let mut b = QueryBuilder::new("UPDATE "); b.push("item_translation SET title = ''");"#,
        r#"const T: &str = "item_translation"; clear(T).await"#,
        r#"clear_table(&pool, "item_translation").await"#,
        r#"Query::insert().into_table(Alias::new("item_translation")).to_owned()"#,
        "Query::delete()\n.from_table(\nAlias::new(\"item_translation\"))",
        r#"Query::update().table((Alias::new("public"), Alias::new("item_translation")))"#,
        r#"Query::insert().into_table(ItemTranslation::Table).to_owned()"#,
        r#"Query::update().table(ItemTranslation::Table).to_owned()"#,
    ] {
        assert!(caught(body, rule), "not caught: {body}");
    }
    for body in [
        r#"sqlx::query("SELECT title FROM item_translation WHERE item_id = $1 FOR UPDATE")"#,
        r#"sqlx::query("INSERT INTO item (id) SELECT item_id FROM item_translation")"#,
        r#"sqlx::query("DELETE FROM url_alias WHERE id = $1")"#,
        r#"let row: ItemTranslation = load().await; bail!("failed to update item translation")"#,
        "// DELETE FROM item_translation\nread()",
    ] {
        assert!(!caught(body, rule), "wrongly caught: {body}");
    }
    for body in [
        r#"sqlx::query("SELECT translation_into_item($1, $2)")"#,
        r#"sqlx::query("INSERT INTO item (id, type) VALUES ($1, $2)").bind(kind::TRANSLATION_KIND)"#,
        r#"sqlx::query("INSERT INTO item (id, type) VALUES ($1, 'translation')")"#,
    ] {
        assert!(caught(body, stores_a_translation), "not caught: {body}");
    }
    assert!(!caught(
        r#"sqlx::query("INSERT INTO item_reference (id) VALUES ($1)").bind(TRANSLATION_KIND)"#,
        stores_a_translation
    ));
    let tests = r#"
        #[cfg(test)]
        mod tests { fn seed() { q("INSERT INTO item_translation VALUES (1)") } }
        #[cfg(test)]
        fn helper() { q("DELETE FROM item_translation") }
        fn after() { q("DELETE FROM url_alias") }
    "#;
    assert!(!units(tests).iter().any(rule), "test code is left out");
    let after_tests = r#"
        #[cfg(test)]
        mod tests { fn seed() {} }
        fn planted() { q("DELETE FROM item_translation") }
    "#;
    assert!(
        units(after_tests).iter().any(rule),
        "code after tests is not"
    );
}

#[test]
fn a_planted_not_a_comment_is_caught() {
    for body in [
        r#"q("SELECT 1 FROM item WHERE kind <> 1")"#,
        r#"q("SELECT 1 FROM item i WHERE i.kind<>1")"#,
        r#"q("SELECT 1 FROM item WHERE item.kind != 1")"#,
        "q(\"SELECT 1 FROM item WHERE kind\n        <>\n        1\")",
        "q(\"SELECT 1 FROM item WHERE kind \\\n        <> 1\")",
        r#"q("SELECT 1 FROM item WHERE KIND <> 1::smallint")"#,
        r##"q(r#"SELECT 1 FROM item WHERE "item"."kind" <> 1"#)"##,
        r#"q("SELECT 1 FROM item WHERE kind /* comment */ <> 1")"#,
        r#"q("SELECT 1 FROM item WHERE (kind) <> (1)")"#,
        r#"q("SELECT 1 FROM item WHERE 1 <> kind")"#,
        r#"q("SELECT 1 FROM item WHERE kind IS DISTINCT FROM 1")"#,
        r#"q("SELECT 1 FROM item WHERE kind NOT IN (1)")"#,
        r#"q("SELECT 1 FROM item WHERE kind NOT IN (1, 8)")"#,
        r#"q("SELECT 1 FROM item WHERE kind NOT IN (7, 1)")"#,
        r#"q("SELECT 1 FROM item WHERE NOT kind = 1")"#,
        r#"q("SELECT 1 FROM item WHERE NOT (i.kind IN (1))")"#,
        r#"q("SELECT 1 FROM item WHERE (kind = 1) IS NOT TRUE")"#,
        r#"q("SELECT 1 FROM item WHERE kind <> ALL (ARRAY[1])")"#,
        r#"q("SELECT 1 FROM item WHERE kind <> ALL($2)")"#,
        r#"q("SELECT 1 FROM item WHERE kind <> $2").bind(COMMENT_CODE)"#,
        r#"q("SELECT 1 FROM item WHERE kind <> item_kind_code('comment')")"#,
        r#"q(&format!("SELECT 1 FROM item WHERE kind <> {COMMENT_CODE}"))"#,
        r#"q(&format!("SELECT 1 FROM item WHERE kind <> {}", COMMENT_CODE))"#,
        r#"q(&format!("{alias}.kind <> 1"))"#,
        r#"q(concat!("SELECT 1 FROM item WHERE kind ", "<> 1"))"#,
        r#"let mut b = QueryBuilder::new("SELECT 1 FROM item WHERE kind <> "); b.push_bind(1);
           b.push("1");"#,
        r#"s.and_where(Expr::col(Item::Kind).ne(1))"#,
        r#"s.and_where(Expr::col((Item::Table, Item::Kind)).ne(COMMENT_CODE))"#,
        r#"s.and_where(Expr::col(Alias::new("kind")).ne(1_i16))"#,
        "s.and_where(\nExpr::col(Alias::new(\"kind\"))\n.is_not_in([1, 8]))",
        r#"s.and_where(Expr::col(Item::Kind).eq(1).not())"#,
        r#"s.and_where(Expr::col(Item::Kind).binary(BinOper::NotEqual, code))"#,
        r#"items.retain(|item| item.kind != COMMENT_CODE)"#,
        r#"items.retain(|item| item.kind != crate::content::kind::COMMENT_CODE)"#,
        r#"items.retain(|item| COMMENT_CODE != item.kind)"#,
        r#"items.retain(|item| item.kind != 1)"#,
        r#"if item.kind != COMMENT_CODE && item.status == 1 { read() }"#,
        r#"if *kind != *COMMENT_CODE { read() }"#,
        r#"items.retain(|item| !matches!(item.kind, COMMENT_CODE))"#,
        "items.retain(|item| !matches!(\n    item.kind,\n    kind::COMMENT_CODE | 8\n))",
        r#"items.retain(|item| !matches!(item.kind, 1 | 8))"#,
        r#"items.retain(|item| !(item.kind == COMMENT_CODE))"#,
        r#"items.retain(|item| !(COMMENT_CODE == item.kind))"#,
    ] {
        assert!(caught(body, by_hand_violation), "not caught: {body}");
    }
    for body in [
        r#"q("SELECT 1 FROM item WHERE kind = 1")"#,
        r#"q("SELECT 1 FROM item WHERE kind = 0")"#,
        r#"q("SELECT 1 FROM item WHERE kind <> 5")"#,
        r#"q("SELECT 1 FROM item WHERE kind <> 10")"#,
        r#"q("SELECT 1 FROM item WHERE kind NOT IN (5, 7)")"#,
        r#"q(&format!("item.kind <> {MEDIA_CODE}"))"#,
        r#"q("SELECT 1 FROM item_type t WHERE t.kind <> 'media'")"#,
        r#"q("SELECT 1 FROM item WHERE status <> 1 AND kind = 0")"#,
        r#"q(&format!("SELECT 1 FROM item WHERE {}", standalone_predicate()))"#,
        r#"items.retain(|item| item.kind != MEDIA_CODE && item.status != 1)"#,
        r#"s.and_where(Expr::col(Item::Status).ne(1))"#,
        r#"items.retain(|item| matches!(item.kind, COMMENT_CODE))"#,
        r#"items.retain(|item| !matches!(item.kind, MEDIA_CODE))"#,
        r#"items.retain(|item| !matches!(item.status, 1 | 2))"#,
        r#"if item.kind == COMMENT_CODE { continue }"#,
        "// kind <> 1\nread()",
    ] {
        assert!(!caught(body, by_hand_violation), "wrongly caught: {body}");
    }
}
