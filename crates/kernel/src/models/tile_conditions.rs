//! The conditions of a tile's placement (BG15 part 14): on which pages, for
//! whom and in which languages the tile is drawn there.
//!
//! [`TileConditions`] is typed: it is read and checked when a placement is
//! saved ([`GivenConditions`]) and never read from untyped JSON on a
//! request. Every condition present must hold, and an empty list is no rule.
//!
//! # Path patterns
//!
//! `paths` and `paths_exclude` hold patterns ([`Glob`]), judged together: the
//! page matches one of `paths` (or there are none) and none of
//! `paths_exclude`. A pattern is matched against the whole path, with its
//! case, after percent decoding:
//!
//! | Written | Matches |
//! |---|---|
//! | `*` | any characters but `/`, or none |
//! | `**` | any characters, `/` too, or none |
//! | `?` | one character but `/` |
//! | `{a,b}` | either; each may hold patterns, and may be empty |
//! | `[abc]`, `[a-z]` | one character of those named |
//! | `\` | the character after it, as itself |
//!
//! `[!a]` and `[^a]` are refused, not read as a class that holds `!`: elsewhere
//! they mean every other character, and here nothing does.
//!
//! A pattern is compiled once in the process and kept by its text
//! ([`crate::pattern_store`]), so no write clears anything and the sites share
//! what they have in common. The store is bounded (`PATTERNS_WEIGHT`).

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use crate::i18n::UiMessage;
use crate::pattern_store::{Outcome, PatternStore};
use crate::services::tile_edit::Problem;

/// The most patterns `paths` or `paths_exclude` may hold.
pub const MAX_PATTERNS: usize = 100;

/// The longest a pattern may be, in bytes.
pub const MAX_PATTERN_BYTES: usize = 255;

/// The most memory a compiled pattern may take, in bytes: a pattern is judged
/// on every page, so what is small to write must be small to run. One a person
/// writes takes less than 16 KiB.
const MAX_COMPILED_BYTES: usize = 128 * 1024;

/// The most memory the kept patterns may take together, in bytes, as
/// [`Glob::weight`] counts it: some 4,000 patterns with a `*` in the middle, or
/// more than 100,000 that are one path or everything under one.
const PATTERNS_WEIGHT: usize = 64 * 1024 * 1024;

/// Every path pattern the process has judged or saved, by its text.
static PATTERNS: LazyLock<PatternStore<Glob, GlobError>> =
    LazyLock::new(|| PatternStore::new(PATTERNS_WEIGHT, Glob::weight));

/// How long the patterns of one page may take to compile before the log says so.
const SLOW_COMPILING: Duration = Duration::from_millis(50);

/// How long a site's next [`SLOW_COMPILING`] warning waits.
const SLOW_WARNING_EVERY: Duration = Duration::from_secs(600);

/// Who sees the tile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Audience {
    /// Everybody.
    #[default]
    Anyone,
    /// Visitors who are not signed in.
    Anonymous,
    /// Signed in people.
    Authenticated,
}

impl Audience {
    fn is_anyone(&self) -> bool {
        *self == Self::Anyone
    }
}

/// The conditions of a placement. What is no rule is not stored.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct TileConditions {
    /// Who sees it.
    #[serde(skip_serializing_if = "Audience::is_anyone")]
    pub audience: Audience,
    /// Only for a holder of one of these roles, by machine name.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    /// Only on the page of an item of one of these content types.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub item_types: Vec<String>,
    /// Only on a page in one of these languages.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
    /// Only on a page whose path matches one of these patterns.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
    /// Not on a page whose path matches one of these patterns.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub paths_exclude: Vec<String>,
}

/// What conditions are judged by: the page and who is looking.
#[derive(Debug, Clone)]
pub struct PageFacts<'a> {
    path: String,
    language: &'a str,
    authenticated: bool,
    roles: &'a [String],
    item_type: Option<&'a str>,
    judging: Arc<Judging>,
}

impl<'a> PageFacts<'a> {
    /// The page at `path`, as its address has it (percent encoded), in
    /// `language`, showing an item of `item_type` if any, for a viewer with
    /// `roles` ([`crate::services::tile::viewer_roles`]).
    pub fn new(
        path: &str,
        language: &'a str,
        authenticated: bool,
        roles: &'a [String],
        item_type: Option<&'a str>,
    ) -> Self {
        Self {
            path: String::from_utf8_lossy(&urlencoding::decode_binary(path.as_bytes()))
                .into_owned(),
            language,
            authenticated,
            roles,
            item_type,
            judging: Arc::default(),
        }
    }

    /// The same page, whose compiling is counted in `judging`.
    pub fn counted_in(mut self, judging: &Arc<Judging>) -> Self {
        self.judging = Arc::clone(judging);
        self
    }

    /// Whether the page's path matches `pattern`, compiled now if the process
    /// does not have it yet.
    fn matches(&self, pattern: &str) -> std::result::Result<bool, GlobError> {
        let compiled = PATTERNS.get(pattern).unwrap_or_else(|| {
            let started = Instant::now();
            let compiled = Glob::compile(pattern).map(Arc::new);
            self.judging.add(started.elapsed());
            PATTERNS.keep(pattern, compiled)
        });
        compiled.map(|glob| glob.matches(&self.path))
    }
}

/// The patterns judging one page has compiled, and how long that took.
#[derive(Debug, Default)]
pub struct Judging {
    patterns: AtomicUsize,
    nanos: AtomicU64,
}

impl Judging {
    fn add(&self, took: Duration) {
        self.patterns.fetch_add(1, Ordering::Relaxed);
        let nanos = u64::try_from(took.as_nanos()).unwrap_or(u64::MAX);
        self.nanos.fetch_add(nanos, Ordering::Relaxed);
    }

    /// How many patterns were compiled.
    pub fn patterns(&self) -> usize {
        self.patterns.load(Ordering::Relaxed)
    }

    /// Say in the log when the page of `site` spent too long compiling.
    pub fn report(&self, site: Uuid) {
        static WARNED: LazyLock<parking_lot::Mutex<HashMap<Uuid, Instant>>> =
            LazyLock::new(Default::default);
        let took = Duration::from_nanos(self.nanos.load(Ordering::Relaxed));
        // Asked first without the lock: nearly every page compiles nothing.
        if took > SLOW_COMPILING && due(&mut WARNED.lock(), site, took, Instant::now()) {
            tracing::warn!(
                %site,
                patterns = self.patterns(),
                milliseconds = took.as_millis(),
                "the path patterns of the site's tiles took long to compile for one page"
            );
        }
    }
}

/// Whether a page of `site` that spent `took` compiling at `now` is worth a
/// warning: more than [`SLOW_COMPILING`], and the site's first in
/// [`SLOW_WARNING_EVERY`]. `warned` holds when each site last had one.
fn due(warned: &mut HashMap<Uuid, Instant>, site: Uuid, took: Duration, now: Instant) -> bool {
    if took <= SLOW_COMPILING {
        return false;
    }
    warned.retain(|_, at| now.saturating_duration_since(*at) < SLOW_WARNING_EVERY);
    if warned.contains_key(&site) {
        return false;
    }
    warned.insert(site, now);
    true
}

impl TileConditions {
    /// Whether every condition holds on `page`. A stored pattern that does not
    /// compile, which no save leaves behind, matches no page in `paths` and
    /// every page in `paths_exclude`, so it never shows what it should hide.
    pub fn hold(&self, page: &PageFacts<'_>) -> bool {
        let one_of = |names: &[String], name: &str| names.iter().any(|n| n == name);
        let audience = match self.audience {
            Audience::Anyone => true,
            Audience::Anonymous => !page.authenticated,
            Audience::Authenticated => page.authenticated,
        };
        // The patterns last: they are the only ones that cost anything.
        audience
            && (self.roles.is_empty() || page.roles.iter().any(|role| one_of(&self.roles, role)))
            && (self.item_types.is_empty()
                || page.item_type.is_some_and(|t| one_of(&self.item_types, t)))
            && (self.languages.is_empty() || one_of(&self.languages, page.language))
            && (self.paths.is_empty()
                || self.paths.iter().any(|p| page.matches(p).unwrap_or(false)))
            && !self
                .paths_exclude
                .iter()
                .any(|p| page.matches(p).unwrap_or(true))
    }

    /// Compile and keep the patterns of conditions just stored, so the next
    /// page compiles none of them.
    pub(crate) fn keep_patterns(&self) {
        for pattern in self.paths.iter().chain(&self.paths_exclude) {
            // One that does not compile is kept as one that does not.
            let _ = PATTERNS.get_or_compile(pattern, Glob::compile);
        }
    }
}

/// The compiled patterns of conditions that may not be stored yet.
#[derive(Debug, Default)]
pub struct GivenPatterns(HashMap<String, Outcome<Glob, GlobError>>);

impl GivenPatterns {
    /// Keep them for the pages to come: called once the save they were
    /// compiled for has committed.
    pub fn keep(&self) {
        for (pattern, compiled) in &self.0 {
            let _ = PATTERNS.keep(pattern, compiled.clone());
        }
    }
}

/// Conditions as somebody gave them, read and with their patterns compiled:
/// what can be judged without asking the database, so that a save does it
/// before it takes the lock the site's other saves wait for.
#[derive(Debug)]
pub struct GivenConditions {
    conditions: TileConditions,
    /// What is not of its shape.
    problems: Vec<Problem>,
    /// What each pattern compiled to, or why it does not.
    patterns: Arc<GivenPatterns>,
}

impl GivenConditions {
    /// Read `given` and compile its patterns. A list with too many is not
    /// compiled: [`Self::check`] refuses it for its length.
    pub fn read(given: &Value) -> Self {
        let mut problems = Vec::new();
        let conditions = Self::shape(given, &mut problems);
        let patterns = [&conditions.paths, &conditions.paths_exclude]
            .into_iter()
            .filter(|patterns| patterns.len() <= MAX_PATTERNS)
            .flatten()
            .map(|p| {
                let compiled = PATTERNS
                    .get(p)
                    .unwrap_or_else(|| Glob::compile(p).map(Arc::new));
                (p.clone(), compiled)
            })
            .collect();
        Self {
            conditions,
            problems,
            patterns: Arc::new(GivenPatterns(patterns)),
        }
    }

    /// The patterns as they compiled, to keep once these conditions are stored.
    pub fn patterns(&self) -> Arc<GivenPatterns> {
        Arc::clone(&self.patterns)
    }

    /// The conditions for a placement on `site` (`None` for the network's),
    /// with everything wrong with them, each under its condition's name. What
    /// `stored`, the placement's conditions as they are, holds already is not
    /// judged again.
    ///
    /// # Errors
    ///
    /// When the database cannot say what the site has.
    pub async fn check(
        self,
        conn: &mut PgConnection,
        site: Option<Uuid>,
        stored: Option<&TileConditions>,
    ) -> Result<(TileConditions, Vec<Problem>)> {
        let none = TileConditions::default();
        let stored = stored.unwrap_or(&none);
        let wrong = [
            ("paths", &self.conditions.paths, &stored.paths),
            (
                "paths_exclude",
                &self.conditions.paths_exclude,
                &stored.paths_exclude,
            ),
        ]
        .into_iter()
        .filter_map(|(field, given, stored)| {
            let message = self.wrong_pattern(given, stored)?;
            Some(Problem { field, message })
        })
        .collect::<Vec<_>>();
        let Self {
            conditions,
            mut problems,
            ..
        } = self;
        problems.extend(wrong);

        // What the site has now, asked only for a name that is new here.
        let network_roles = "SELECT machine_name::text FROM roles \
                             WHERE tenant_id IS NULL AND machine_name = ANY($2)";
        let site_roles = "SELECT machine_name::text FROM roles \
                          WHERE tenant_id = $1 AND machine_name = ANY($2)";
        for (field, sql, names, stored, message) in [
            (
                "roles",
                if site.is_some() {
                    site_roles
                } else {
                    network_roles
                },
                &conditions.roles,
                &stored.roles,
                "There is no role named {name} here.",
            ),
            (
                "item_types",
                "SELECT type::text FROM item_type WHERE kind = 'content' AND type = ANY($2) \
                 UNION SELECT type::text FROM site_item_type WHERE tenant_id = $1 AND type = ANY($2)",
                &conditions.item_types,
                &stored.item_types,
                "There is no content type named {name} here.",
            ),
            (
                "languages",
                "SELECT id::text FROM language WHERE id = ANY($2)",
                &conditions.languages,
                &stored.languages,
                "The language {name} is not enabled.",
            ),
        ] {
            let new: Vec<&String> = names.iter().filter(|n| !stored.contains(n)).collect();
            if new.is_empty() {
                continue;
            }
            let known: HashSet<String> = sqlx::query_scalar(sql)
                .bind(site)
                .bind(&new)
                .fetch_all(&mut *conn)
                .await
                .with_context(|| format!("failed to look up the {field} of a placement"))?
                .into_iter()
                .collect();
            if let Some(name) = new.into_iter().find(|name| !known.contains(*name)) {
                problems.push(Problem {
                    field,
                    message: UiMessage::new(message).arg("name", name),
                });
            }
        }
        Ok((conditions, problems))
    }

    /// What is wrong with `patterns`, of which `stored` are there already: the
    /// first of them alone.
    fn wrong_pattern(&self, patterns: &[String], stored: &[String]) -> Option<UiMessage> {
        let mut new = patterns.iter().filter(|p| !stored.contains(p));
        if patterns.len() > MAX_PATTERNS {
            return new.next().map(|_| {
                UiMessage::new("There may be at most {max} patterns.")
                    .arg("max", MAX_PATTERNS.to_string())
            });
        }
        new.find_map(|p| {
            let why = self.patterns.0.get(p)?.as_ref().err()?;
            Some(why.message(p))
        })
    }

    /// `given` as conditions, one condition at a time so that each that is not
    /// of its shape is refused by its own name.
    fn shape(given: &Value, problems: &mut Vec<Problem>) -> TileConditions {
        let mut read = TileConditions::default();
        let Some(given) = given.as_object() else {
            problems.push(Problem {
                field: "conditions",
                message: UiMessage::new("The conditions must be an object."),
            });
            return read;
        };
        for (name, value) in given {
            let list = match name.as_str() {
                "audience" => {
                    // A text alone: an enum also reads `{"anonymous": null}`.
                    match value.as_str().map(|_| Audience::deserialize(value)) {
                        Some(Ok(audience)) => read.audience = audience,
                        _ => problems.push(Problem {
                            field: "audience",
                            message: UiMessage::new(
                                "The audience must be anyone, anonymous or authenticated.",
                            ),
                        }),
                    }
                    continue;
                }
                "roles" => ("roles", &mut read.roles),
                "item_types" => ("item_types", &mut read.item_types),
                "languages" => ("languages", &mut read.languages),
                "paths" => ("paths", &mut read.paths),
                "paths_exclude" => ("paths_exclude", &mut read.paths_exclude),
                _ => {
                    problems.push(Problem {
                        field: "conditions",
                        message: UiMessage::new("There is no condition named {name}.")
                            .arg("name", name),
                    });
                    continue;
                }
            };
            // The database stores no NUL. A text said twice is one text.
            match Vec::<String>::deserialize(value) {
                Ok(texts) if !texts.iter().any(|t| t.contains('\0')) => {
                    let mut seen = HashSet::new();
                    *list.1 = texts
                        .into_iter()
                        .filter(|t| seen.insert(t.clone()))
                        .collect();
                }
                _ => problems.push(Problem {
                    field: list.0,
                    message: UiMessage::new("This condition must be a list of texts."),
                }),
            }
        }
        read
    }
}

/// Why a pattern does not compile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobError {
    /// It is empty, and would match no page.
    Empty,
    /// It is longer than [`MAX_PATTERN_BYTES`].
    TooLong,
    /// A `{` or `[` is not closed.
    NotClosed(char),
    /// A `}` or `]` closes nothing.
    NotOpened(char),
    /// `[]` names no character.
    EmptyClass,
    /// A class starts with `!` or `^`.
    Negated,
    /// A range such as `[z-a]` ends before it starts.
    Backwards,
    /// It ends in `\`, with nothing after it.
    Escape,
    /// Compiled, it takes too much memory.
    TooLarge,
}

impl GlobError {
    /// What to tell the person who wrote `pattern`.
    fn message(self, pattern: &str) -> UiMessage {
        let message = match self {
            Self::Empty => return UiMessage::new("A pattern cannot be empty."),
            Self::TooLong => {
                return UiMessage::new("A pattern is at most {max} bytes long.")
                    .arg("max", MAX_PATTERN_BYTES.to_string());
            }
            Self::NotClosed(c) => {
                UiMessage::new("The pattern {pattern} has a {character} that is not closed.")
                    .arg("character", c)
            }
            Self::NotOpened(c) => UiMessage::new(
                "The pattern {pattern} has a {character} that closes nothing. Write a backslash before it to mean the character itself.",
            )
            .arg("character", c),
            Self::EmptyClass => {
                UiMessage::new("The pattern {pattern} has brackets with no character in them.")
            }
            Self::Negated => UiMessage::new(
                "The pattern {pattern} has brackets that start with ! or ^. Write a backslash before it to mean the character itself.",
            ),
            Self::Backwards => {
                UiMessage::new("The pattern {pattern} has a range that ends before it starts.")
            }
            Self::Escape => {
                UiMessage::new("The pattern {pattern} ends in a backslash with nothing after it.")
            }
            Self::TooLarge => UiMessage::new("The pattern {pattern} is too complex."),
        };
        message.arg("pattern", pattern)
    }
}

/// A compiled path pattern.
#[derive(Debug, Clone)]
pub struct Glob(Matcher);

#[derive(Debug, Clone)]
enum Matcher {
    /// One path, or when `open` everything that starts as it does: a pattern
    /// with nothing in it but a `**` at its end, as most are.
    Plain { text: String, open: bool },
    /// Any other: one regular expression, anchored at both ends. The engine
    /// never goes back over what it read, so a match takes time in proportion
    /// to the path, whatever the pattern.
    Expression(regex::Regex),
}

impl Glob {
    /// Compile `pattern` (the grammar is in the [module docs](self)).
    ///
    /// # Errors
    ///
    /// Why it does not compile.
    pub fn compile(pattern: &str) -> std::result::Result<Self, GlobError> {
        if pattern.is_empty() {
            return Err(GlobError::Empty);
        }
        if pattern.len() > MAX_PATTERN_BYTES {
            return Err(GlobError::TooLong);
        }
        if let Some((text, open)) = plain(pattern) {
            return Ok(Self(Matcher::Plain { text, open }));
        }
        regex::RegexBuilder::new(&expression(pattern)?)
            .size_limit(MAX_COMPILED_BYTES)
            // One brace is one level, so a pattern of nothing else is read.
            .nest_limit(MAX_PATTERN_BYTES as u32 * 2)
            .build()
            .map(|expression| Self(Matcher::Expression(expression)))
            .map_err(|_| GlobError::TooLarge)
    }

    /// Whether the whole of `path`, percent decoded, matches.
    pub fn matches(&self, path: &str) -> bool {
        match &self.0 {
            Matcher::Plain { text, open: true } => path.starts_with(text.as_str()),
            Matcher::Plain { text, open: false } => path == text,
            Matcher::Expression(expression) => expression.is_match(path),
        }
    }

    /// The memory `pattern` takes once compiled and used, in bytes, and rather
    /// more than less: as measured, an expression takes 6 KiB, up to 350 bytes
    /// for a character and up to 2 KiB for a `*` or a `?`.
    fn weight(pattern: &str) -> usize {
        if plain(pattern).is_some() {
            return 256 + 2 * pattern.len();
        }
        let wild = pattern.bytes().filter(|b| matches!(b, b'*' | b'?')).count();
        8 * 1024 + 400 * pattern.len() + 2200 * wild
    }
}

/// The text `pattern` stands for, and whether a `**` ends it, when it holds no
/// other syntax.
pub(crate) fn plain(pattern: &str) -> Option<(String, bool)> {
    let mut text = String::with_capacity(pattern.len());
    let mut chars = pattern.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => text.push(chars.next()?),
            '*' => {
                let rest = chars.as_str();
                let deep = !rest.is_empty() && rest.chars().all(|c| c == '*');
                return deep.then_some((text, true));
            }
            '?' | '{' | '}' | '[' | ']' => return None,
            c => text.push(c),
        }
    }
    Some((text, false))
}

/// The regular expression of `pattern`.
fn expression(pattern: &str) -> std::result::Result<String, GlobError> {
    let mut out = String::from(r"\A(?:");
    let mut open = 0usize;
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' => literal(&mut out, chars.next().ok_or(GlobError::Escape)?),
            '*' => {
                let mut deep = false;
                while chars.next_if_eq(&'*').is_some() {
                    deep = true;
                }
                out.push_str(if deep { "(?s:.)*" } else { "[^/]*" });
            }
            '?' => out.push_str("[^/]"),
            '{' => {
                open += 1;
                out.push_str("(?:");
            }
            ',' if open > 0 => out.push('|'),
            '}' => {
                open = open.checked_sub(1).ok_or(GlobError::NotOpened('}'))?;
                out.push(')');
            }
            '[' => class(&mut out, &mut chars)?,
            ']' => return Err(GlobError::NotOpened(']')),
            c => literal(&mut out, c),
        }
    }
    if open > 0 {
        return Err(GlobError::NotClosed('{'));
    }
    out.push_str(r")\z");
    Ok(out)
}

/// `c` and nothing else, in a regular expression or in a class of one.
fn literal(out: &mut String, c: char) {
    out.push_str(&format!(r"\x{{{:x}}}", u32::from(c)));
}

/// The class whose `[` was just read.
fn class(
    out: &mut String,
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
) -> std::result::Result<(), GlobError> {
    /// The next character of the class, `None` at its end.
    fn next(
        chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    ) -> std::result::Result<Option<char>, GlobError> {
        match chars.next().ok_or(GlobError::NotClosed('['))? {
            ']' => Ok(None),
            '\\' => chars.next().map(Some).ok_or(GlobError::Escape),
            c => Ok(Some(c)),
        }
    }
    if matches!(chars.peek(), Some('!' | '^')) {
        return Err(GlobError::Negated);
    }
    out.push('[');
    let mut empty = true;
    while let Some(first) = next(chars)? {
        empty = false;
        literal(out, first);
        // A `-` is a range between two characters, and itself at either end.
        let mut ahead = chars.clone();
        if ahead.next() == Some('-') && ahead.next().is_some_and(|c| c != ']') {
            chars.next();
            let Some(last) = next(chars)? else { break };
            if last < first {
                return Err(GlobError::Backwards);
            }
            out.push('-');
            literal(out, last);
        }
    }
    if empty {
        return Err(GlobError::EmptyClass);
    }
    out.push(']');
    Ok(())
}

#[cfg(test)]
// Tests are allowed to use unwrap freely.
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_pattern_matches_what_the_grammar_says() {
        for (pattern, matched, not) in [
            (
                "/about",
                &["/about"][..],
                &["/about/", "/abou", "/About", "x/about", "/about\n"][..],
            ),
            (
                "/blog/*",
                &["/blog/", "/blog/x", "/blog/a b"],
                &["/blog", "/blog/x/y", "/Blog/x"],
            ),
            (
                "/blog/**",
                &["/blog/", "/blog/x", "/blog/x/y/", "/blog/a\nb"],
                &["/blog", "/blogs/x"],
            ),
            ("/a***", &["/a", "/a/b/c"], &["/b"]),
            ("**", &["", "/", "/a/b"], &[]),
            ("*", &["", "a"], &["/"]),
            ("/pag*", &["/pag", "/page"], &["/pages/x"]),
            (
                "/page?",
                &["/page1", "/pageé"],
                &["/page", "/page12", "/page/"],
            ),
            (
                "/{news,blog}/**",
                &["/news/x", "/blog/x/y"],
                &["/new/x", "/news,blog/x"],
            ),
            (
                "/shop{,/**}",
                &["/shop", "/shop/a/b"],
                &["/shopping", "/sho"],
            ),
            ("/{a,b{1,2}}", &["/a", "/b1", "/b2"], &["/b", "/a1"]),
            ("/a,b", &["/a,b"], &["/a", "/b"]),
            ("/v[abc]", &["/va", "/vc"], &["/vd", "/v", "/vab"]),
            ("/v[0-9a]", &["/v0", "/v9", "/va"], &["/vb", "/v-"]),
            ("/v[-a]", &["/v-", "/va"], &["/vb"]),
            ("/v[a-]", &["/v-", "/va"], &["/vb"]),
            (r"/v[\]\-z]", &["/v]", "/v-", "/vz"], &["/va"]),
            (r"/v[\!a]", &["/v!", "/va"], &["/vb"]),
            // Nothing of the engine's own syntax reaches it.
            ("/v[&&a.d]", &["/v&", "/v.", "/vd"], &["/vx"]),
            ("/a.b+(c)|$", &["/a.b+(c)|$"], &["/axb+(c)|$", "/abb(c)"]),
            (r"/\d\*\\", &[r"/d*\"], &["/1", r"/\d"]),
            (r"/\{a\}\[1\]\?", &["/{a}[1]?"], &["/a1x"]),
        ] {
            let glob = Glob::compile(pattern).unwrap_or_else(|e| panic!("{pattern}: {e:?}"));
            for path in matched {
                assert!(glob.matches(path), "{pattern} and {path:?}");
            }
            for path in not {
                assert!(!glob.matches(path), "{pattern} and {path:?}");
            }
        }
    }

    #[test]
    fn a_pattern_that_says_nothing_clear_is_refused() {
        for (pattern, why) in [
            ("", GlobError::Empty),
            ("/{a,b", GlobError::NotClosed('{')),
            ("/a}", GlobError::NotOpened('}')),
            ("/[ab", GlobError::NotClosed('[')),
            ("/[a-", GlobError::NotClosed('[')),
            ("/[]", GlobError::EmptyClass),
            ("/a]", GlobError::NotOpened(']')),
            ("/[!a]", GlobError::Negated),
            ("/[^a]", GlobError::Negated),
            ("/[z-a]", GlobError::Backwards),
            (r"/a\", GlobError::Escape),
            (r"/[a\", GlobError::Escape),
        ] {
            assert_eq!(Glob::compile(pattern).unwrap_err(), why, "{pattern}");
        }
        assert!(Glob::compile(&"a".repeat(255)).is_ok());
        assert_eq!(
            Glob::compile(&"a".repeat(256)).unwrap_err(),
            GlobError::TooLong
        );
        // The deepest there can be is read, not refused for its depth.
        let deep = format!("{}{}", "{".repeat(127), "}".repeat(127));
        assert!(Glob::compile(&deep).is_ok());
    }

    #[test]
    fn a_small_pattern_never_makes_a_huge_one() {
        for pattern in ["?".repeat(255), "*?".repeat(127)] {
            assert_eq!(
                Glob::compile(&pattern).unwrap_err(),
                GlobError::TooLarge,
                "{pattern}"
            );
        }
        // What a person may write is far from the bound.
        assert!(Glob::compile("/{news,blog,events}/[0-9][0-9][0-9][0-9]/**/*-??").is_ok());
    }

    #[test]
    fn the_path_is_decoded_once() {
        let roles = Vec::new();
        let holds = |pattern: &str, path: &str| {
            TileConditions {
                paths: vec![pattern.to_string()],
                ..Default::default()
            }
            .hold(&PageFacts::new(path, "en", false, &roles, None))
        };
        assert!(holds("/a b", "/a%20b"));
        assert!(holds("/perché", "/perch%C3%A9"));
        assert!(holds("/perché", "/perché"));
        assert!(holds("/100%", "/100%25"));
        assert!(holds("/%2541", "/%252541"));
        assert!(!holds("/A", "/%2541"));
        // Not text at all: still a path, that a pattern can keep a tile off.
        assert!(holds("/x*", "/x%FF"));
    }

    #[test]
    fn a_page_drawn_again_compiles_nothing() {
        let roles = Vec::new();
        let own = Uuid::now_v7().simple().to_string();
        let conditions = TileConditions {
            paths: vec![format!("/{own}/*/x"), format!("/{own}/{{")],
            paths_exclude: vec![format!("/{own}/b/**")],
            ..Default::default()
        };
        let draw = |conditions: &TileConditions| {
            let judging = Arc::default();
            let path = format!("/{own}/a/x");
            let page = PageFacts::new(&path, "en", false, &roles, None).counted_in(&judging);
            (conditions.hold(&page), judging.patterns())
        };
        // The second pattern of `paths` is not reached.
        assert_eq!(draw(&conditions), (true, 2));
        assert_eq!(draw(&conditions), (true, 0));
        // Another placement, of any site, with a pattern of the first.
        let other = TileConditions {
            paths: conditions.paths[..1].to_vec(),
            ..Default::default()
        };
        assert_eq!(draw(&other), (true, 0));
        // One that does not compile is tried once.
        let broken = TileConditions {
            paths: conditions.paths[1..].to_vec(),
            ..Default::default()
        };
        assert_eq!(draw(&broken), (false, 1));
        assert_eq!(draw(&broken), (false, 0));
        assert!(PATTERNS.weight() <= PATTERNS_WEIGHT);
    }

    #[test]
    fn what_a_save_compiled_is_kept_once_it_is_stored() {
        let roles = Vec::new();
        let own = Uuid::now_v7().simple().to_string();
        let given = GivenConditions::read(&json!({ "paths": [format!("/{own}/?")] }));
        assert!(PATTERNS.get(&format!("/{own}/?")).is_none());
        given.patterns().keep();
        let judging = Arc::default();
        let path = format!("/{own}/x");
        let page = PageFacts::new(&path, "en", false, &roles, None).counted_in(&judging);
        assert!(given.conditions.hold(&page));
        assert_eq!(judging.patterns(), 0);
    }

    #[test]
    fn a_site_is_warned_of_slow_compiling_once_in_a_while() {
        let mut warned = HashMap::new();
        let (one, other) = (Uuid::now_v7(), Uuid::now_v7());
        let (long, now) = (SLOW_COMPILING + Duration::from_nanos(1), Instant::now());
        assert!(!due(&mut warned, one, SLOW_COMPILING, now));
        assert!(due(&mut warned, one, long, now));
        assert!(!due(&mut warned, one, long, now + SLOW_WARNING_EVERY / 2));
        assert!(due(&mut warned, other, long, now + SLOW_WARNING_EVERY / 2));
        assert!(due(&mut warned, one, long, now + SLOW_WARNING_EVERY));
        // A site that has been quiet since is not remembered.
        assert!(due(&mut warned, one, long, now + SLOW_WARNING_EVERY * 9));
        assert_eq!(warned.len(), 1);
    }

    #[test]
    fn only_rules_are_stored() {
        let given = GivenConditions::read(
            &json!({ "audience": "anyone", "roles": [], "paths": [], "languages": ["en"] }),
        );
        assert!(given.problems.is_empty());
        assert_eq!(
            serde_json::to_value(&given.conditions).unwrap(),
            json!({ "languages": ["en"] })
        );
        assert_eq!(
            serde_json::from_value::<TileConditions>(json!({})).unwrap(),
            TileConditions::default()
        );
        assert!(serde_json::from_value::<TileConditions>(json!({ "path": [] })).is_err());
    }

    #[test]
    fn a_stored_pattern_is_never_refused() {
        let wrong = |patterns: &[String], stored: &[String]| {
            GivenConditions::read(&json!({ "paths": patterns }))
                .wrong_pattern(patterns, stored)
                .is_some()
        };
        let many: Vec<String> = (0..101).map(|n| format!("/{n}")).collect();
        assert!(!wrong(&many, &many));
        assert!(wrong(&many, &many[1..]));
        let odd = vec!["/{".to_string(), "/ok".to_string()];
        assert!(!wrong(&odd, &odd[..1]));
        assert!(wrong(&odd, &many));
    }
}
