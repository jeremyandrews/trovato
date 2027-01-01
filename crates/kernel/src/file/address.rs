//! File addresses: the one rule for reading, printing and checking the name
//! of a stored file (BG83a).
//!
//! Every other place in the kernel that reads a file's name out of text,
//! decodes it, encodes it, checks it is safe, or decides which stored file it
//! names calls this module. `file_address_guard` (in this module's tests)
//! fails when a source file outside it holds its own copy of the rule.
//!
//! # The rule
//!
//! - **A name** is the storage key after `local://`: any valid UTF-8 text.
//!   Spaces, brackets, quotes, commas, `&`, `%`, `#`, `?`, `+`, accents, other
//!   scripts and emoji are ordinary characters. A name is refused only when
//!   it is empty, starts with `/`, holds a NUL, another control character or
//!   `\`, or has a path segment that is exactly `.` or `..`
//!   ([`is_valid_name`]). `a..b.jpg` is a good name.
//! - **Stored form.** `file_managed.uri` is `local://{name}` and
//!   `file_managed.public_path` is `/files/{name}`, the name decoded, as it
//!   always was ([`uri_of`], [`stored_public_path`]).
//! - **Printed form.** Every `/files/` address, and every storage or CDN
//!   address, is the name percent encoded segment by segment: each byte but
//!   `A-Z a-z 0-9 - . _ ~` in a segment, with the `/` between segments kept
//!   ([`encode`], [`files_address`], [`under`]). An ordinary name's address is
//!   the name itself.
//! - **Read form.** A text may hold an address plain, percent encoded, or
//!   with HTML entities (`&amp;`, `&#39;`). After `/files/`, `?` and `#` end
//!   the path and a valid percent sequence is decoded, as a browser does; a
//!   path that does not then decode as strict UTF-8 is taken literally
//!   (`100%.jpg`). After `local://` the text is a storage key: the literal
//!   key is tried first, then its decoded form. A request for
//!   `/files/{path}` is read the same way ([`read_request_path`]).
//! - **Where a name ends.** Characters alone cannot say: `see /files/a/b
//!   (1).jpg here` is readable only by knowing the stored files. So each
//!   address in a text gives candidates: every place it may end, up to a hard
//!   end (the quote that opened the attribute or string it is in, `<`, `>`, a
//!   backtick, a control character such as a line break, or the end of the
//!   text). A candidate may end only where the next character could not go on
//!   a name (not a letter, digit, combining mark, or one of `/ _ . ~ - %`).
//!   The longest candidate that is a stored file of the same site wins
//!   ([`resolved_sql`]). Work is bounded: a candidate is at most
//!   [`MAX_RAW_BYTES`] of text and [`MAX_NAME_BYTES`] decoded, an address
//!   gives at most [`MAX_ENDS`] candidates, a text at most [`MAX_CANDIDATES`],
//!   and a save looks them all up in the statement it already runs.
//! - **Accents typed two ways.** An exact match wins. When there is none, a
//!   match after NFC normalization counts when exactly one stored file of the
//!   site fits. The `/files/` route and the reference index answer alike.
//!
//! Which item may show a file is not decided here: a file belongs to a media
//! item (`file_managed.media_id`), and is served to a visitor who may see an
//! item that uses it (`crate::access::files`).

use std::collections::{BTreeSet, HashMap};

use anyhow::{Context, Result};
use serde_json::Value;
use sqlx::PgConnection;
use unicode_normalization::UnicodeNormalization;
use uuid::Uuid;

/// What a storage key follows in a stored URI and in a text.
pub const KEY_SCHEME: &str = "local://";

/// What a file's public address begins with on this kernel's own host.
pub const FILES_PATH: &str = "/files/";

/// The longest name a stored file can have, in bytes: `file_managed.uri` is a
/// `VARCHAR(512)` holding [`KEY_SCHEME`] and the name.
pub const MAX_NAME_BYTES: usize = 512 - KEY_SCHEME.len();

/// The most text one candidate spans, in bytes: a longest name with every
/// byte percent encoded, and room for entities.
pub const MAX_RAW_BYTES: usize = 2048;

/// The most candidates one address in a text gives.
pub const MAX_ENDS: usize = 48;

/// The most candidates one read of a value gives, over all its addresses.
pub const MAX_CANDIDATES: usize = 50_000;

// -----------------------------------------------------------------------------
// Checking and printing
// -----------------------------------------------------------------------------

/// Whether `name` is a name a file may have: not empty, no leading `/`, no
/// NUL or other control character, no `\`, and no segment that is exactly
/// `.` or `..`.
pub fn is_valid_name(name: &str) -> bool {
    !name.is_empty()
        && !name.starts_with('/')
        && !name.chars().any(|c| c.is_control() || c == '\\')
        && name
            .split('/')
            .all(|segment| segment != "." && segment != "..")
}

/// Whether `key` is a storage key the file store writes to: a valid name
/// ([`is_valid_name`]) with no empty segment, so it names one place under the
/// store's root.
pub fn is_valid_key(key: &str) -> bool {
    is_valid_name(key) && key.split('/').all(|segment| !segment.is_empty())
}

/// `name` percent encoded segment by segment: every byte but
/// `A-Z a-z 0-9 - . _ ~` of each segment, the `/` between them kept. An
/// ordinary name is its own encoding.
pub fn encode(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for (n, segment) in name.split('/').enumerate() {
        if n > 0 {
            out.push('/');
        }
        out.push_str(&urlencoding::encode(segment));
    }
    out
}

/// The address the kernel prints for the file named `name` on its own host:
/// `/files/` and the name encoded ([`encode`]).
pub fn files_address(name: &str) -> String {
    format!("{FILES_PATH}{}", encode(name))
}

/// The address of the file named `name` under the base URL `base` (a file
/// store's or a CDN's, `/files` by default): the name encoded ([`encode`]).
pub fn under(base: &str, name: &str) -> String {
    format!("{}/{}", base.trim_end_matches('/'), encode(name))
}

/// The address of the derivative of the file named `name` in the versioned
/// style segment `segment` (`<style>.<version>`, or a bare style name; ASCII
/// letters, digits, `_`, `-` and `.`, which print as themselves):
/// `/files/styles/{segment}/` and the name encoded ([`encode`]).
pub fn derivative_address(segment: &str, name: &str) -> String {
    format!("{FILES_PATH}styles/{segment}/{}", encode(name))
}

/// The name a stored URI holds: what follows `local://`; `None` for a URI of
/// another scheme.
pub fn key_of(uri: &str) -> Option<&str> {
    uri.strip_prefix(KEY_SCHEME)
}

/// [`key_of`], or the URI itself when it has another scheme: what the
/// addresses of a stored file are made from.
pub fn key_or_uri(uri: &str) -> &str {
    key_of(uri).unwrap_or(uri)
}

/// The stored URI of the file named `name`: `local://{name}`.
pub fn uri_of(name: &str) -> String {
    format!("{KEY_SCHEME}{name}")
}

/// The stored form of the address the file named `name` is served at,
/// `/files/{name}` decoded, as `file_managed.public_path` holds it.
pub fn stored_public_path(name: &str) -> String {
    format!("{FILES_PATH}{name}")
}

/// The name a stored public path (`file_managed.public_path`) serves.
pub fn name_of_public_path(path: &str) -> Option<&str> {
    path.strip_prefix(FILES_PATH)
}

/// The address of the file at `uri` on this kernel's own host
/// ([`files_address`] of its key).
pub fn files_address_of_uri(uri: &str) -> String {
    files_address(key_or_uri(uri))
}

// -----------------------------------------------------------------------------
// Decoding
// -----------------------------------------------------------------------------

/// `raw` with each valid percent sequence decoded, when the result is strict
/// UTF-8; `raw` as it is otherwise, and wherever a `%` starts no valid
/// sequence.
pub fn decode(raw: &str) -> String {
    if !raw.contains('%') {
        return raw.to_string();
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(high), Some(low)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(high << 4 | low);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| raw.to_string())
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// `raw` with the HTML entities a text may write an address with decoded:
/// `&amp;`, `&lt;`, `&gt;`, `&quot;`, `&apos;` and numeric ones (`&#39;`,
/// `&#x27;`). Anything else is kept as it is.
fn unescape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find('&') {
        out.push_str(&rest[..at]);
        let tail = &rest[at..];
        let Some(semi) = tail
            .char_indices()
            .take_while(|(i, _)| *i < 12)
            .find_map(|(i, c)| (c == ';').then_some(i))
        else {
            out.push('&');
            rest = &tail[1..];
            continue;
        };
        let entity = &tail[1..semi];
        let decoded = match entity {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => entity.strip_prefix('#').and_then(|number| {
                let code = match number.strip_prefix(['x', 'X']) {
                    Some(hex) => u32::from_str_radix(hex, 16).ok(),
                    None => number.parse::<u32>().ok(),
                };
                code.and_then(char::from_u32)
            }),
        };
        match decoded {
            Some(c) => {
                out.push(c);
                rest = &tail[semi + 1..];
            }
            None => {
                out.push('&');
                rest = &tail[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

/// The name a `/files/` path `raw` (what follows `/files/`, as the text or a
/// request holds it) reads as: cut at `?` or `#`, decoded ([`decode`]), and
/// valid ([`is_valid_name`]); `None` when it is not.
fn read_files_path(raw: &str) -> Option<String> {
    let path = raw.split(['?', '#']).next().unwrap_or_default();
    let name = decode(path);
    (name.len() <= MAX_NAME_BYTES && is_valid_name(&name)).then_some(name)
}

/// The name a request for `/files/{raw}` asks for, `raw` as the request line
/// holds it (encoded): decoded as a text's `/files/` address is, once; `None`
/// for a name no file can have, which answers 404.
pub fn read_request_path(raw: &str) -> Option<String> {
    read_files_path(raw)
}

/// The name the address `url` names when it is a `/files/` address of this
/// kernel's own host, read as a text's is ([`read_request_path`]).
pub fn read_files_url(url: &str) -> Option<String> {
    read_files_path(url.strip_prefix(FILES_PATH)?)
}

// -----------------------------------------------------------------------------
// Reading a text
// -----------------------------------------------------------------------------

/// The names one address in a text may be, best first: longest first, and at
/// one length the text as written before its entities are decoded, and (after
/// `local://`) the literal key before the decoded one.
#[derive(Debug, Clone, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Candidates(Vec<String>);

impl Candidates {
    /// The names, best first.
    pub fn names(&self) -> &[String] {
        &self.0
    }
}

/// One address found in a text: where its marker starts, and each candidate
/// with the byte offset its text ends at, best first.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Place {
    start: usize,
    candidates: Vec<(String, usize)>,
}

impl Place {
    fn names(&self) -> Candidates {
        Candidates(self.candidates.iter().map(|(n, _)| n.clone()).collect())
    }
}

/// Whether a name may go on past `c`: a candidate never ends before it.
fn goes_on(c: char) -> bool {
    c.is_alphanumeric()
        || matches!(c, '/' | '_' | '.' | '~' | '-' | '%')
        || unicode_normalization::char::is_combining_mark(c)
}

/// Every address in `text`, as candidates, taking at most `budget` of them
/// and counting them off it.
fn places(text: &str, budget: &mut usize) -> Vec<Place> {
    let mut found = Vec::new();
    for (marker, files) in [(KEY_SCHEME, false), (FILES_PATH, true)] {
        let mut from = 0;
        while *budget > 0
            && let Some(at) = text[from..].find(marker)
        {
            let start = from + at;
            let after = start + marker.len();
            from = after;
            let place = place_at(text, start, after, files, budget);
            if !place.candidates.is_empty() {
                found.push(place);
            }
        }
    }
    found.sort_by_key(|p| p.start);
    found
}

/// The candidates of the address whose marker is at `start` and whose path
/// begins at `after`.
fn place_at(text: &str, start: usize, after: usize, files: bool, budget: &mut usize) -> Place {
    // The quote that opened the attribute or string the address is in, if
    // any, ends it.
    let quote = text[..start]
        .chars()
        .next_back()
        .filter(|c| matches!(c, '"' | '\''));
    let mut ends = Vec::new();
    let mut hard = None;
    let mut chars = text[after..].char_indices().peekable();
    while let Some((offset, c)) = chars.next() {
        let at = after + offset;
        if at - after > MAX_RAW_BYTES {
            break;
        }
        if Some(c) == quote || matches!(c, '<' | '>' | '`') || c.is_control() {
            hard = Some(at);
            break;
        }
        let next = at + c.len_utf8();
        let ends_here = match chars.peek() {
            None => {
                if next - after <= MAX_RAW_BYTES {
                    hard = Some(next);
                }
                break;
            }
            Some((_, n)) => !goes_on(*n),
        };
        if ends_here && ends.len() < MAX_ENDS - 1 {
            ends.push(next);
        }
    }
    if let Some(hard) = hard
        && hard > after
        && ends.last() != Some(&hard)
    {
        ends.push(hard);
    }
    let mut candidates: Vec<(String, usize)> = Vec::new();
    for &end in ends.iter().rev() {
        let raw = &text[after..end];
        let mut forms = vec![raw.to_string()];
        if raw.contains('&') {
            let unescaped = unescape_html(raw);
            if unescaped != raw {
                forms.push(unescaped);
            }
        }
        for form in forms {
            let names = if files {
                read_files_path(&form).into_iter().collect::<Vec<_>>()
            } else {
                let decoded = decode(&form);
                let mut names = vec![form];
                if decoded != names[0] {
                    names.push(decoded);
                }
                names
                    .into_iter()
                    .filter(|n| n.len() <= MAX_NAME_BYTES && is_valid_name(n))
                    .collect()
            };
            for name in names {
                if *budget == 0 {
                    break;
                }
                if !candidates.iter().any(|(n, _)| *n == name) {
                    *budget -= 1;
                    candidates.push((name, end));
                }
            }
        }
    }
    Place { start, candidates }
}

/// The addresses a value holds, each as its candidates: what a save looks up
/// in one statement ([`resolved_sql`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Named {
    places: BTreeSet<Candidates>,
}

impl Named {
    /// The addresses every string of `value` holds, at any depth.
    pub fn in_value(value: &Value) -> Self {
        let mut named = Self::default();
        let mut budget = MAX_CANDIDATES;
        named.walk(value, &mut budget);
        named
    }

    /// The addresses `text` holds.
    pub fn in_text(text: &str) -> Self {
        let mut named = Self::default();
        let mut budget = MAX_CANDIDATES;
        named.read(text, &mut budget);
        named
    }

    fn walk(&mut self, value: &Value, budget: &mut usize) {
        match value {
            Value::String(s) => self.read(s, budget),
            Value::Array(values) => values.iter().for_each(|v| self.walk(v, budget)),
            Value::Object(map) => map.values().for_each(|v| self.walk(v, budget)),
            _ => {}
        }
    }

    fn read(&mut self, text: &str, budget: &mut usize) {
        if !text.contains(KEY_SCHEME) && !text.contains(FILES_PATH) {
            return;
        }
        self.places
            .extend(places(text, budget).iter().map(Place::names));
    }

    /// Whether it holds no address.
    pub fn is_empty(&self) -> bool {
        self.places.is_empty()
    }

    /// Add what `other` holds.
    pub fn extend(&mut self, other: Self) {
        self.places.extend(other.places);
    }

    /// Each address, as its candidates.
    pub fn places(&self) -> impl Iterator<Item = &Candidates> {
        self.places.iter()
    }

    /// Whether any address may be `name` (no stored file considered).
    pub fn may_be(&self, name: &str) -> bool {
        self.places.iter().any(|c| c.0.iter().any(|n| n == name))
    }

    /// The values [`resolved_sql`] binds for these places, numbered from 1 in
    /// their order ([`Self::places`]).
    pub fn params(&self) -> Params {
        Params::of(self.places.iter())
    }
}

/// The arrays [`resolved_sql`] reads: for each candidate, its place's number,
/// its name, and the name NFC normalized, places and candidates in order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Params {
    /// The place of each candidate, numbered from 1.
    pub place: Vec<i32>,
    /// Each candidate's name.
    pub name: Vec<String>,
    /// Each candidate's name, NFC normalized.
    pub nfc: Vec<String>,
}

impl Params {
    /// The parameters of `places`, numbered from 1 in the order given.
    pub fn of<'a>(places: impl Iterator<Item = &'a Candidates>) -> Self {
        let mut params = Self::default();
        for (n, candidates) in places.enumerate() {
            let place = i32::try_from(n + 1).unwrap_or(i32::MAX);
            for name in &candidates.0 {
                params.place.push(place);
                params.nfc.push(name.nfc().collect());
                params.name.push(name.clone());
            }
        }
        params
    }
}

/// The files the places of [`Params`] bound at `place`, `name` and `nfc` (SQL
/// expressions, placeholders written in code) name among the files of the
/// site `site` (an SQL expression), as SQL: a relation of `(place, file_id,
/// name)`, at most one row per place. For each place its candidates are
/// tried best first: a file of the site served at `/files/{name}`
/// (`public_path`), then one stored at `local://{name}`, then, when exactly
/// one file of the site does, one whose name is the candidate once both are
/// NFC normalized; the first candidate that names a file wins. Constant SQL.
pub fn resolved_sql(site: &str, place: &str, name: &str, nfc: &str) -> String {
    format!(
        "(SELECT DISTINCT ON (c.place) c.place, m.id AS file_id, c.name \
          FROM unnest({place}::int4[], {name}::text[], {nfc}::text[]) \
               WITH ORDINALITY AS c(place, name, nfc, ord) \
          CROSS JOIN LATERAL ( \
              SELECT f.id, 0 AS how FROM file_managed f \
               WHERE f.public_path = '{FILES_PATH}' || c.name AND f.tenant_id = {site} \
              UNION ALL \
              SELECT f.id, 1 FROM file_managed f \
               WHERE f.uri = '{KEY_SCHEME}' || c.name AND f.tenant_id = {site} \
              UNION ALL \
              SELECT n.id, 2 FROM ( \
                  SELECT min(f.id::text)::uuid AS id, count(*) AS n FROM file_managed f \
                   WHERE f.tenant_id = {site} \
                     AND (normalize(f.uri, NFC) = '{KEY_SCHEME}' || c.nfc \
                          OR normalize(f.public_path, NFC) = '{FILES_PATH}' || c.nfc)) n \
               WHERE n.n = 1 \
          ) m \
          ORDER BY c.place, c.ord, m.how)"
    )
}

/// What the places of `named` name among the files of the site `site`, in
/// one statement: for each place that names a file, the file and the
/// candidate that named it ([`resolved_sql`]).
///
/// # Errors
///
/// The statement's failure.
pub async fn resolve(
    conn: &mut PgConnection,
    site: Uuid,
    named: &Named,
) -> Result<HashMap<Candidates, (Uuid, String)>> {
    if named.is_empty() {
        return Ok(HashMap::new());
    }
    let params = named.params();
    let rows: Vec<(i32, Uuid, String)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        "SELECT r.place, r.file_id, r.name FROM {} r",
        resolved_sql("$1", "$2", "$3", "$4")
    )))
    .bind(site)
    .bind(&params.place)
    .bind(&params.name)
    .bind(&params.nfc)
    .fetch_all(conn)
    .await
    .context("failed to look up the files a text names")?;
    let places: Vec<&Candidates> = named.places().collect();
    Ok(rows
        .into_iter()
        .filter_map(|(place, file, name)| {
            let at = usize::try_from(place).ok()?.checked_sub(1)?;
            Some(((*places.get(at)?).clone(), (file, name)))
        })
        .collect())
}

/// The file of the site `site` the one name `name` names, exactly or, when
/// exactly one fits, after NFC normalization: how the `/files/` route finds a
/// file its exact lookup did not ([`resolved_sql`] for one candidate).
///
/// # Errors
///
/// The statement's failure.
pub async fn resolve_name(conn: &mut PgConnection, site: Uuid, name: &str) -> Result<Option<Uuid>> {
    let one = Candidates(vec![name.to_string()]);
    let params = Params::of(std::iter::once(&one));
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT r.file_id FROM {} r",
        resolved_sql("$1", "$2", "$3", "$4")
    )))
    .bind(site)
    .bind(&params.place)
    .bind(&params.name)
    .bind(&params.nfc)
    .fetch_optional(conn)
    .await
    .context("failed to look up the file a name names")
}

/// `text` with every address whose winning candidate `named` says (the
/// candidate and file [`resolve`] gave for its place) is one of `files`
/// taken out: the marker and the candidate's text, and nothing else. Says
/// whether it changed.
pub fn remove_addresses(
    text: &mut String,
    resolved: &HashMap<Candidates, (Uuid, String)>,
    files: &[Uuid],
) -> bool {
    let mut budget = MAX_CANDIDATES;
    let mut cuts: Vec<(usize, usize)> = places(text, &mut budget)
        .into_iter()
        .filter_map(|place| {
            let (file, name) = resolved.get(&place.names())?;
            if !files.contains(file) {
                return None;
            }
            let end = place.candidates.iter().find(|(n, _)| n == name)?.1;
            Some((place.start, end))
        })
        .collect();
    if cuts.is_empty() {
        return false;
    }
    // Later cuts first, so each range still holds; an address inside another
    // one's text is already gone with it.
    cuts.sort_unstable();
    let mut kept: Vec<(usize, usize)> = Vec::new();
    for cut in cuts {
        match kept.last_mut() {
            Some(last) if cut.0 < last.1 => last.1 = last.1.max(cut.1),
            _ => kept.push(cut),
        }
    }
    for (start, end) in kept.into_iter().rev() {
        text.replace_range(start..end, "");
    }
    true
}

/// Whether the text of the values `fields` (a `jsonb` SQL expression) may
/// name the file row `file` by its address, as SQL: it holds an address, and
/// the longest run of ASCII letters and digits of the last segment of the
/// file's name, or a `%` or `&#` that may spell it. Never false where the
/// reader finds the name, so a caller that must be exact decides with
/// [`resolve`] among the rows it narrows to. Constant SQL.
pub fn may_name_sql(fields: &str, file: &str) -> String {
    // The text of the values is made once per row (`OFFSET 0` keeps the
    // planner from folding it back into each test), not once per test.
    format!(
        "EXISTS (SELECT 1 FROM (SELECT {fields}::text AS t OFFSET 0) named_text \
          WHERE (strpos(named_text.t, '{FILES_PATH}') > 0 OR strpos(named_text.t, '{KEY_SCHEME}') > 0) \
            AND (strpos(named_text.t, '%') > 0 OR strpos(named_text.t, '&#') > 0 \
                 OR strpos(named_text.t, COALESCE((SELECT m[1] FROM regexp_matches( \
                        regexp_replace({file}.uri, '^.*/', ''), '[A-Za-z0-9]+', 'g') AS m \
                        ORDER BY length(m[1]) DESC LIMIT 1), '')) > 0))"
    )
}

#[cfg(test)]
// Test code: an unwrap or expect that fails is the failure report.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn read(text: &str) -> Vec<Vec<String>> {
        let mut budget = MAX_CANDIDATES;
        places(text, &mut budget)
            .into_iter()
            .map(|p| p.names().0)
            .collect()
    }

    fn first(text: &str) -> Vec<String> {
        read(text).into_iter().next().unwrap_or_default()
    }

    #[test]
    fn a_name_is_refused_only_for_what_could_escape_the_store() {
        for good in [
            "a..b.jpg",
            "IMG_2459 (1).jpg",
            "it's \"x\".jpg",
            "100%.jpg",
            "a?b#c.jpg",
            " lead",
            "trail ",
            "写真/🐟.jpg",
            "a//b",
        ] {
            assert!(is_valid_name(good), "{good:?}");
        }
        for bad in [
            "", "/a", "a/../b", "..", ".", "a/./b", "a\0b", "a\\b", "a\nb", "a\u{7f}",
        ] {
            assert!(!is_valid_name(bad), "{bad:?}");
        }
        assert!(!is_valid_key("a//b") && is_valid_key("a/b"));
    }

    #[test]
    fn an_ordinary_name_prints_as_itself() {
        assert_eq!(
            files_address("2026/12/a_b-1.~x.jpg"),
            "/files/2026/12/a_b-1.~x.jpg"
        );
        assert_eq!(
            files_address("2026/IMG_2459 (1).jpg"),
            "/files/2026/IMG_2459%20%281%29.jpg"
        );
        assert_eq!(encode("100%/a#b?c+d&e"), "100%25/a%23b%3Fc%2Bd%26e");
        assert_eq!(
            under("https://cdn.example/x/", "a b"),
            "https://cdn.example/x/a%20b"
        );
    }

    #[test]
    fn a_files_path_decodes_as_a_browser_does() {
        assert_eq!(decode("a%20b"), "a b");
        assert_eq!(decode("100%.jpg"), "100%.jpg");
        assert_eq!(decode("a%FFb"), "a%FFb", "invalid UTF-8 stays literal");
        assert_eq!(decode("%e5%86%99"), "写");
        assert_eq!(
            read_request_path("a%2520b.jpg").as_deref(),
            Some("a%20b.jpg")
        );
        assert_eq!(read_request_path("a.jpg?x=1#y").as_deref(), Some("a.jpg"));
        for refused in ["sub/%2e%2e/x", "..%2fx", "%2fx", "x%00", "a%5cb", "/x", ""] {
            assert_eq!(read_request_path(refused), None, "{refused}");
        }
        assert_eq!(
            read_request_path("%252e%252e/x").as_deref(),
            Some("%2e%2e/x")
        );
        assert_eq!(
            read_files_url("/files/a%20b.jpg?w=1").as_deref(),
            Some("a b.jpg")
        );
        assert_eq!(read_files_url("/other/a.jpg"), None);
    }

    #[test]
    fn candidates_run_to_a_hard_end_longest_first() {
        assert_eq!(
            first("see /files/a/b (1).jpg here"),
            ["a/b (1).jpg here", "a/b (1).jpg", "a/b (1", "a/b ", "a/b"]
        );
        let attribute = first("<img src=\"/files/it's &quot;x&quot;.jpg\" alt=\"\">");
        assert_eq!(attribute[..2], ["it's &quot;x&quot;.jpg", "it's \"x\".jpg"]);
        assert_eq!(first("<a href='/files/a b.jpg'>x</a>")[0], "a b.jpg");
        assert_eq!(first("/files/a#1.jpg")[0], "a", "a hash ends the path");
        assert_eq!(first("local://a#1.jpg")[0], "a#1.jpg", "but not a key");
        assert_eq!(first("local://a%20b.jpg")[..2], ["a%20b.jpg", "a b.jpg"]);
        assert!(
            read("/files/../x local://a/../b /files/%2e%2e/c")
                .iter()
                .all(|c| c.iter().all(|n| is_valid_name(n)))
        );
        assert_eq!(first("/files/café.jpg\n/files/b.jpg"), ["café.jpg"]);
    }

    #[test]
    fn erasure_cuts_the_winning_text_alone() {
        let mut text = "前 /files/d/a (1).jpg 中 /files/d/a 後".to_string();
        let named = Named::in_text(&text);
        let (short, long) = (Uuid::now_v7(), Uuid::now_v7());
        let mut resolved = HashMap::new();
        for place in named.places() {
            if place.names().contains(&"d/a (1).jpg".to_string()) {
                resolved.insert(place.clone(), (long, "d/a (1).jpg".to_string()));
            } else {
                resolved.insert(place.clone(), (short, "d/a".to_string()));
            }
        }
        assert!(remove_addresses(&mut text, &resolved, &[short]));
        assert_eq!(text, "前 /files/d/a (1).jpg 中  後");
    }

    fn name_strategy() -> impl Strategy<Value = String> {
        let segment = proptest::collection::vec(
            prop_oneof![
                Just('a'),
                Just('Z'),
                Just('7'),
                Just(' '),
                Just('('),
                Just(')'),
                Just('['),
                Just('%'),
                Just('#'),
                Just('?'),
                Just('&'),
                Just('+'),
                Just(','),
                Just(';'),
                Just('\''),
                Just('"'),
                Just('.'),
                Just('-'),
                Just('é'),
                Just('\u{301}'),
                Just('写'),
                Just('🐟'),
                Just('<'),
                any::<char>(),
            ],
            1..12,
        )
        .prop_map(|chars| chars.into_iter().collect::<String>());
        proptest::collection::vec(segment, 1..4)
            .prop_map(|segments| segments.join("/"))
            .prop_filter("a valid name", |n| {
                is_valid_key(n) && n.len() <= MAX_NAME_BYTES
            })
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(512))]

        /// Encode then read gives back the name, for any valid name, in an
        /// attribute and at the route.
        #[test]
        fn encode_then_read_gives_back_the_name(name in name_strategy()) {
            prop_assert_eq!(read_request_path(&encode(&name)), Some(name.clone()));
            let text = format!("<img src=\"{}\" alt=\"x\">", files_address(&name));
            prop_assert!(Named::in_text(&text).places().next()
                .is_some_and(|c| c.names().first() == Some(&name)));
        }

        /// The reader never panics, and every name it offers is valid and
        /// within the bounds.
        #[test]
        fn the_reader_never_panics(text in ".{0,300}", tail in "[/a-z%&#;. ]{0,40}") {
            for text in [text.clone(), format!("x /files/{text}{tail}"), format!("'local://{tail}{text}'")] {
                let named = Named::in_text(&text);
                for place in named.places() {
                    for name in place.names() {
                        prop_assert!(is_valid_name(name) && name.len() <= MAX_NAME_BYTES);
                    }
                }
                let mut copy = text.clone();
                let resolved: HashMap<_, _> = named.places()
                    .filter_map(|p| Some((p.clone(), (Uuid::nil(), p.names().first()?.clone()))))
                    .collect();
                remove_addresses(&mut copy, &resolved, &[Uuid::nil()]);
            }
        }
    }

    /// The sources that may build a file address or hold a character class
    /// for file paths without calling this module, each with its reason.
    const GUARD_EXCEPTIONS: &[(&str, &str)] = &[
        (
            "routes/file.rs",
            "declares the `/files/{*path}` route itself",
        ),
        (
            "routes/image_style.rs",
            "declares the `/files/styles/...` derivative route itself",
        ),
        (
            "routes/plugin_api.rs",
            "route patterns of plugins, not file addresses",
        ),
    ];

    /// A source file outside this module that holds its own copy of the rule
    /// (a character class for file paths, or a hand built `/files/` address)
    /// fails this, unless [`GUARD_EXCEPTIONS`] lists it with its reason.
    #[test]
    fn file_address_guard() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut stack = vec![root.clone()];
        let mut offenders = Vec::new();
        let copies = [
            "format!(\"/files/",
            "\"/files/\".to",
            "\"/files/\" +",
            "concat!(\"/files/",
            "strip_prefix(\"/files/\")",
            "strip_prefix(\"local://\")",
            "format!(\"local://",
            "A-Za-z0-9/_",
            "fn is_path_char",
            "'/' | '_' | '-' | '.' | '~'",
        ];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).expect("read the source tree") {
                let path = entry.expect("a source entry").path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs") {
                    continue;
                }
                let relative = path
                    .strip_prefix(&root)
                    .expect("under src")
                    .to_string_lossy()
                    .replace('\\', "/");
                if relative == "file/address.rs"
                    || relative.ends_with("tests.rs")
                    || relative.contains("/tests/")
                    || GUARD_EXCEPTIONS.iter().any(|(file, _)| *file == relative)
                {
                    continue;
                }
                let source = std::fs::read_to_string(&path).expect("read a source file");
                // A file's own tests may spell addresses out.
                let code = source.split("\nmod tests {").next().unwrap_or_default();
                for (n, line) in code.lines().enumerate() {
                    let line = line.trim_start();
                    if line.starts_with("//") {
                        continue;
                    }
                    if let Some(copy) = copies.iter().find(|c| line.contains(*c)) {
                        offenders.push(format!("{relative}:{}: {copy}", n + 1));
                    }
                }
            }
        }
        assert!(
            offenders.is_empty(),
            "a copy of the file address rule outside crate::file::address; call it instead \
             (or list a true exception in GUARD_EXCEPTIONS with its reason):\n{}",
            offenders.join("\n")
        );
    }
}
