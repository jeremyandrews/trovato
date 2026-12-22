//! The pure formatting the plan does for looks: trimming text and markup,
//! numbers by locale, dates. No clock (the request time is an input), no
//! database, no Tera: what a look's template prints is decided here, so a
//! plan is testable with plain data.

use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, Timelike, Utc};

/// How a trim counts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unit {
    /// Characters.
    Characters,
    /// Words.
    Words,
}

impl Unit {
    /// The unit a setting names; anything else counts characters.
    pub fn named(name: &str) -> Self {
        if name == "words" {
            Unit::Words
        } else {
            Unit::Characters
        }
    }
}

/// `text` cut to at most `length` characters or words, always at a word
/// boundary, with `ellipsis` after a cut. Whether it was cut.
///
/// A single word longer than the whole length is cut inside it rather than
/// shown empty.
pub fn trim_text(text: &str, length: usize, unit: Unit, ellipsis: &str) -> (String, bool) {
    let text = text.trim();
    let length = length.max(1);
    match unit {
        Unit::Words => {
            // Only the words kept, and one more to tell whether it was cut.
            let mut words = text.split_whitespace();
            let kept: Vec<&str> = words.by_ref().take(length).collect();
            if words.next().is_none() {
                return (text.to_string(), false);
            }
            (format!("{}{ellipsis}", kept.join(" ")), true)
        }
        Unit::Characters => {
            if text.chars().count() <= length {
                return (text.to_string(), false);
            }
            // The longest prefix of whole words within `length` characters:
            // cut at the last whitespace at or before the limit.
            let limit_byte = text
                .char_indices()
                .nth(length)
                .map_or(text.len(), |(i, _)| i);
            let head = &text[..limit_byte];
            let next_is_space = text[limit_byte..]
                .chars()
                .next()
                .is_some_and(char::is_whitespace);
            let cut = if next_is_space {
                head
            } else {
                match head.rfind(char::is_whitespace) {
                    Some(i) if i > 0 => &head[..i],
                    _ => head,
                }
            };
            let cut = cut.trim_end().trim_end_matches([',', ';', ':', '-']);
            (format!("{cut}{ellipsis}"), true)
        }
    }
}

/// The elements that have no end tag.
const VOID: &[&str] = &[
    "area", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track", "wbr",
];

/// One piece of markup: a tag, or text between tags.
enum Piece<'a> {
    Open(&'a str, &'a str),
    Close(&'a str, &'a str),
    Void(&'a str),
    Text(&'a str),
}

fn pieces(html: &str) -> Vec<Piece<'_>> {
    let mut out = Vec::new();
    let mut rest = html;
    while !rest.is_empty() {
        match rest.find('<') {
            Some(0) => {
                let end = rest.find('>').map_or(rest.len(), |i| i + 1);
                let tag = &rest[..end];
                let inner = tag.trim_start_matches('<').trim_end_matches('>');
                let name: String = inner
                    .trim_start_matches('/')
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric())
                    .collect::<String>()
                    .to_ascii_lowercase();
                let name_ref = {
                    let start = usize::from(inner.starts_with('/')) + 1;
                    &tag[start..(start + name.len()).min(tag.len())]
                };
                if inner.starts_with('!') || name.is_empty() {
                    out.push(Piece::Void(tag));
                } else if inner.starts_with('/') {
                    out.push(Piece::Close(name_ref, tag));
                } else if inner.ends_with('/') || VOID.contains(&name.as_str()) {
                    out.push(Piece::Void(tag));
                } else {
                    out.push(Piece::Open(name_ref, tag));
                }
                rest = &rest[end..];
            }
            Some(i) => {
                out.push(Piece::Text(&rest[..i]));
                rest = &rest[i..];
            }
            None => {
                out.push(Piece::Text(rest));
                rest = "";
            }
        }
    }
    out
}

/// The characters a reader sees in `text` (markup text, entities counted
/// as one).
fn visible_chars(text: &str) -> usize {
    let mut count = 0;
    let mut in_entity = false;
    for c in text.chars() {
        if in_entity {
            if c == ';' || c.is_whitespace() {
                in_entity = false;
            }
            continue;
        }
        if c == '&' {
            in_entity = true;
        }
        count += 1;
    }
    count
}

/// `html` (markup already through its text format) cut to at most `length`
/// visible characters or words, at a word boundary, with `ellipsis` after a
/// cut, and every element still open at the cut closed, innermost first, so
/// the result is balanced and nothing after it on the page is swallowed.
/// Whether it was cut.
pub fn trim_html(html: &str, length: usize, unit: Unit, ellipsis: &str) -> (String, bool) {
    let length = length.max(1);
    let total = match unit {
        Unit::Characters => pieces(html)
            .iter()
            .map(|p| match p {
                Piece::Text(t) => visible_chars(t),
                _ => 0,
            })
            .sum::<usize>(),
        Unit::Words => {
            let text = crate::content::page_meta::plain_text(html);
            text.split_whitespace().count()
        }
    };
    let budget_left = |used: usize| length.saturating_sub(used);
    if total <= length {
        return (html.to_string(), false);
    }
    let mut out = String::new();
    let mut open: Vec<&str> = Vec::new();
    let mut used = 0usize;
    // Whether the text before the cut point ended inside a word, so a block
    // boundary still separates words.
    for piece in pieces(html) {
        match piece {
            Piece::Open(name, tag) => {
                out.push_str(tag);
                open.push(name);
            }
            Piece::Close(name, tag) => {
                out.push_str(tag);
                if let Some(at) = open.iter().rposition(|n| n.eq_ignore_ascii_case(name)) {
                    open.truncate(at);
                }
            }
            Piece::Void(tag) => out.push_str(tag),
            Piece::Text(text) => {
                let size = match unit {
                    Unit::Characters => visible_chars(text),
                    Unit::Words => text.split_whitespace().count(),
                };
                if used + size <= length {
                    out.push_str(text);
                    used += size;
                    continue;
                }
                // The cut falls in this text.
                let left = budget_left(used);
                let (cut, _) = trim_entity_text(text, left, unit);
                out.push_str(&cut);
                // The ellipsis is a setting's text, not markup.
                out.push_str(&crate::routes::helpers::html_escape(ellipsis));
                for name in open.iter().rev() {
                    out.push_str("</");
                    out.push_str(name);
                    out.push('>');
                }
                return (out, true);
            }
        }
    }
    (out, false)
}

/// [`trim_text`] for markup text, which may hold character references:
/// never cut inside one. No ellipsis.
fn trim_entity_text(text: &str, left: usize, unit: Unit) -> (String, bool) {
    if left == 0 {
        return (String::new(), true);
    }
    match unit {
        Unit::Words => {
            let mut words = 0;
            let mut end = 0;
            let mut in_word = false;
            for (i, c) in text.char_indices() {
                if c.is_whitespace() {
                    if in_word {
                        words += 1;
                        end = i;
                        if words == left {
                            break;
                        }
                    }
                    in_word = false;
                } else {
                    in_word = true;
                }
            }
            (text[..end].trim_end().to_string(), true)
        }
        Unit::Characters => {
            let mut count = 0;
            let mut last_space = None;
            let mut in_entity = false;
            let mut limit = text.len();
            for (i, c) in text.char_indices() {
                if in_entity {
                    if c == ';' || c.is_whitespace() {
                        in_entity = false;
                    }
                    continue;
                }
                if count == left {
                    limit = i;
                    break;
                }
                if c.is_whitespace() {
                    last_space = Some(i);
                }
                if c == '&' {
                    in_entity = true;
                }
                count += 1;
            }
            let next_is_space = text[limit..].chars().next().is_none_or(char::is_whitespace);
            let end = if next_is_space {
                limit
            } else {
                last_space.unwrap_or(0)
            };
            (text[..end].trim_end().to_string(), true)
        }
    }
}

/// `html` (markup already through its text format) with each outermost
/// table inside a box that scrolls it, never the page: focusable, so a
/// keyboard can scroll it, and a region named by the table's caption, or
/// "Table" for a table without one. Text with no table comes back as it
/// was.
pub fn scroll_tables(html: String) -> String {
    if opens_at(&html).is_none() {
        return html;
    }
    let mut out = String::with_capacity(html.len() + 128);
    let mut rest = html.as_str();
    while let Some(start) = opens_at(rest) {
        let end = start + table_len(&rest[start..]);
        let table = &rest[start..end];
        let name = own_caption(table)
            .map(crate::content::page_meta::plain_text)
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| crate::i18n::text("Table", &[]));
        out.push_str(&rest[..start]);
        out.push_str("<div class=\"table-scroll\" tabindex=\"0\" role=\"region\" aria-label=\"");
        out.push_str(&crate::routes::helpers::html_escape(&name));
        out.push_str("\">");
        out.push_str(table);
        out.push_str("</div>");
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

/// Whether `html` starts with a `<table` tag: the name followed by a space
/// or `>`, so `<tbody` and `<tablex` are not one.
fn is_open(html: &str) -> bool {
    html.starts_with("<table") && matches!(html.as_bytes().get(6), Some(b' ' | b'>'))
}

/// Where the first `<table` tag in `html` starts.
fn opens_at(html: &str) -> Option<usize> {
    html.match_indices("<table")
        .map(|(at, _)| at)
        .find(|&at| is_open(&html[at..]))
}

/// The length of the table `html` starts with, through the `</table>` that
/// closes it (nested tables counted), or all of `html` when none does. One
/// pass over the tags: nesting never makes it look again at text it passed.
fn table_len(html: &str) -> usize {
    const CLOSE: &str = "</table>";
    let mut depth = 0usize;
    let mut at = 0;
    while let Some(found) = html[at..].find('<') {
        let tag = &html[at + found..];
        if tag.starts_with(CLOSE) {
            at += found + CLOSE.len();
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return at;
            }
        } else {
            depth += usize::from(is_open(tag));
            at += found + 1;
        }
    }
    html.len()
}

/// The inner markup of the caption `table` (starting with its own `<table`)
/// holds before any table nested in it: a nested table's caption is not its.
fn own_caption(table: &str) -> Option<&str> {
    let body = &table[1..];
    let end = opens_at(body).unwrap_or(body.len());
    let at = body[..end].find("<caption")?;
    let inner = &body[at..end];
    let open = inner.find('>')? + 1;
    let close = inner.find("</caption>")?;
    inner.get(open..close)
}

/// The decimal and thousands separators of a locale.
pub fn separators(locale: &str) -> (char, char) {
    match locale.split('-').next().unwrap_or(locale) {
        "de" | "it" | "es" | "pt" | "nl" | "id" | "tr" | "da" => (',', '.'),
        // A narrow no-break space groups thousands in these.
        "fr" | "ru" | "pl" | "cs" | "sv" | "fi" | "nb" | "uk" => (',', '\u{202f}'),
        _ => ('.', ','),
    }
}

/// `value` with `scale` decimals (as stored when `None`), the locale's
/// decimal separator and, with `thousands`, its grouping.
pub fn number(value: f64, scale: Option<u32>, thousands: bool, locale: &str) -> String {
    let raw = match scale {
        Some(scale) => format!("{value:.*}", scale as usize),
        None => {
            if value.fract() == 0.0 && value.abs() < 1e15 {
                format!("{value:.0}")
            } else {
                let s = format!("{value}");
                s
            }
        }
    };
    group_number(&raw, thousands, locale)
}

/// A stored integer, every digit kept (a float holds only 53 bits), with the
/// locale's grouping when `thousands`.
pub fn integer(value: i128, thousands: bool, locale: &str) -> String {
    group_number(&value.to_string(), thousands, locale)
}

/// `raw`, a number written with `.` and no grouping, in the locale's
/// separators.
fn group_number(raw: &str, thousands: bool, locale: &str) -> String {
    let (decimal, group) = separators(locale);
    let raw = raw.to_string();
    let (sign, raw) = match raw.strip_prefix('-') {
        Some(rest) => ("-", rest.to_string()),
        None => ("", raw),
    };
    let (whole, fraction) = match raw.split_once('.') {
        Some((w, f)) => (w.to_string(), Some(f.to_string())),
        None => (raw, None),
    };
    let whole = if thousands {
        let digits: Vec<char> = whole.chars().collect();
        let mut grouped = String::new();
        for (i, c) in digits.iter().enumerate() {
            if i > 0 && (digits.len() - i).is_multiple_of(3) {
                grouped.push(group);
            }
            grouped.push(*c);
        }
        grouped
    } else {
        whole
    };
    match fraction {
        Some(f) => format!("{sign}{whole}{decimal}{f}"),
        None => format!("{sign}{whole}"),
    }
}

/// `value` shortened with a unit letter: `1.2k`, `3.4M`, `5.6B`, `7.8T`;
/// below a thousand as it is.
pub fn compact(value: f64, scale: u32, locale: &str) -> String {
    let abs = value.abs();
    let (divisor, suffix) = if abs >= 1e12 {
        (1e12, "T")
    } else if abs >= 1e9 {
        (1e9, "B")
    } else if abs >= 1e6 {
        (1e6, "M")
    } else if abs >= 1e3 {
        (1e3, "k")
    } else {
        (1.0, "")
    };
    let shown = number(value / divisor, Some(scale), false, locale);
    // `1.0k` reads as `1k`.
    let (decimal, _) = separators(locale);
    let zero = format!("{decimal}{}", "0".repeat(scale as usize));
    let shown = if scale > 0 {
        shown
            .strip_suffix(&zero)
            .map_or(shown.clone(), str::to_string)
    } else {
        shown
    };
    format!("{shown}{suffix}")
}

/// `value` as a percentage: times a hundred when it is a `fraction`.
pub fn percent(value: f64, scale: u32, fraction: bool, locale: &str) -> String {
    let shown = if fraction { value * 100.0 } else { value };
    let number = number(shown, Some(scale), true, locale);
    match locale.split('-').next().unwrap_or(locale) {
        "de" | "fr" | "sv" | "fi" | "nb" | "da" | "cs" | "ru" | "pl" => format!("{number}\u{a0}%"),
        _ => format!("{number}%"),
    }
}

/// The symbol of an ISO 4217 code the kernel knows, `None` for any other.
fn currency_symbol(code: &str) -> Option<&'static str> {
    Some(match code {
        "USD" => "$",
        "EUR" => "€",
        "GBP" => "£",
        "JPY" => "¥",
        "CNY" => "¥",
        "INR" => "₹",
        "KRW" => "₩",
        "CHF" => "CHF",
        "CAD" => "CA$",
        "AUD" => "A$",
        "BRL" => "R$",
        "RUB" => "₽",
        "PLN" => "zł",
        _ => return None,
    })
}

/// `value` as an amount of `code` (ISO 4217), with its symbol or its code,
/// placed and separated as the locale writes money.
pub fn currency(value: f64, code: &str, scale: u32, symbol: bool, locale: &str) -> String {
    let code = code.trim().to_ascii_uppercase();
    let amount = number(value.abs(), Some(scale), true, locale);
    let sign = if value < 0.0 { "-" } else { "" };
    let mark = if symbol {
        currency_symbol(&code).map_or_else(|| code.clone(), str::to_string)
    } else {
        code.clone()
    };
    let after = matches!(
        locale.split('-').next().unwrap_or(locale),
        "de" | "fr" | "it" | "es" | "pt" | "nl" | "ru" | "pl" | "sv" | "fi" | "da" | "cs" | "nb"
    );
    if after {
        format!("{sign}{amount}\u{a0}{mark}")
    } else if mark.chars().all(|c| c.is_ascii_uppercase()) {
        format!("{sign}{mark}\u{a0}{amount}")
    } else {
        format!("{sign}{mark}{amount}")
    }
}

/// A stored date as an instant, and whether it carries a time of day: a
/// Unix timestamp, an RFC 3339 string, `YYYY-MM-DDTHH:MM[:SS]` or
/// `YYYY-MM-DD`; also `{value: …}`.
pub fn parse_date(value: &serde_json::Value) -> Option<(DateTime<Utc>, bool)> {
    let value = value.get("value").unwrap_or(value);
    if let Some(ts) = value.as_i64() {
        return DateTime::from_timestamp(ts, 0).map(|d| (d, true));
    }
    let text = value.as_str()?.trim();
    if let Ok(d) = DateTime::parse_from_rfc3339(text) {
        return Some((d.with_timezone(&Utc), true));
    }
    for pattern in [
        "%Y-%m-%dT%H:%M:%S",
        "%Y-%m-%dT%H:%M",
        "%Y-%m-%d %H:%M:%S",
        "%Y-%m-%d %H:%M",
    ] {
        if let Ok(d) = NaiveDateTime::parse_from_str(text, pattern) {
            return Some((d.and_utc(), true));
        }
    }
    NaiveDate::parse_from_str(text, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|d| (d.and_utc(), false))
}

/// The machine readable form of `date`, for `<time datetime>`: a date alone
/// when it has no time of day.
pub fn iso(date: DateTime<Utc>, has_time: bool) -> String {
    if has_time {
        date.format("%Y-%m-%dT%H:%M:%SZ").to_string()
    } else {
        date.format("%Y-%m-%d").to_string()
    }
}

/// `date` in a preset form, as the locale writes it: `short` all digits,
/// `medium` with the month abbreviated, `long` with it in full, `long_time`
/// with the time of day too.
pub fn preset(date: DateTime<Utc>, preset: &str, locale: &str) -> String {
    let primary = locale.split('-').next().unwrap_or(locale);
    match preset {
        "short" => match primary {
            "en" => date.format("%-m/%-d/%Y").to_string(),
            "de" | "ru" | "pl" | "fi" | "cs" | "nb" | "da" => date.format("%d.%m.%Y").to_string(),
            "ja" | "zh" | "ko" => date.format("%Y/%m/%d").to_string(),
            "nl" => date.format("%d-%m-%Y").to_string(),
            "sv" => date.format("%Y-%m-%d").to_string(),
            _ => date.format("%d/%m/%Y").to_string(),
        },
        "medium" => {
            let full = crate::theme::localized_month_name(date.month(), locale);
            let month: String = if matches!(primary, "ja" | "zh" | "ko") {
                return crate::theme::format_date_localized(&date, locale);
            } else {
                full.chars().take(3).collect()
            };
            match primary {
                "en" => format!("{month} {}, {}", date.day(), date.year()),
                "de" => format!("{}. {month}. {}", date.day(), date.year()),
                _ => format!("{} {month} {}", date.day(), date.year()),
            }
        }
        "long_time" => {
            let day = crate::theme::format_date_localized(&date, locale);
            crate::theme::format_date_time_localized(&day, &date, locale)
        }
        _ => crate::theme::format_date_localized(&date, locale),
    }
}

/// The tokens a custom date pattern may use, longest first so `MMMM` is
/// read before `MM`.
pub const DATE_TOKENS: &[&str] = &[
    "YYYY", "MMMM", "MMM", "YY", "MM", "DD", "HH", "hh", "mm", "ss", "M", "D", "H", "h", "A",
];

/// Whether `pattern` uses only [`DATE_TOKENS`] and characters that are not
/// letters: a letter outside a token is refused on save.
pub fn valid_pattern(pattern: &str) -> bool {
    let mut rest = pattern;
    while let Some(c) = rest.chars().next() {
        if let Some(token) = DATE_TOKENS.iter().find(|t| rest.starts_with(*t)) {
            rest = &rest[token.len()..];
        } else if c.is_alphabetic() {
            return false;
        } else {
            rest = &rest[c.len_utf8()..];
        }
    }
    true
}

/// `date` written by `pattern` (see [`DATE_TOKENS`]); anything not a token
/// is copied as it is.
pub fn custom(date: DateTime<Utc>, pattern: &str, locale: &str) -> String {
    let month = crate::theme::localized_month_name(date.month(), locale);
    let mut out = String::new();
    let mut rest = pattern;
    while let Some(c) = rest.chars().next() {
        let Some(token) = DATE_TOKENS.iter().find(|t| rest.starts_with(*t)) else {
            out.push(c);
            rest = &rest[c.len_utf8()..];
            continue;
        };
        let hour12 = match date.hour() % 12 {
            0 => 12,
            h => h,
        };
        out.push_str(&match *token {
            "YYYY" => format!("{:04}", date.year()),
            "YY" => format!("{:02}", date.year() % 100),
            "MMMM" => month.to_string(),
            "MMM" => month.chars().take(3).collect(),
            "MM" => format!("{:02}", date.month()),
            "M" => date.month().to_string(),
            "DD" => format!("{:02}", date.day()),
            "D" => date.day().to_string(),
            "HH" => format!("{:02}", date.hour()),
            "H" => date.hour().to_string(),
            "hh" => format!("{hour12:02}"),
            "h" => hour12.to_string(),
            "mm" => format!("{:02}", date.minute()),
            "ss" => format!("{:02}", date.second()),
            "A" => if date.hour() < 12 { "AM" } else { "PM" }.to_string(),
            _ => String::new(),
        });
        rest = &rest[token.len()..];
    }
    out
}

/// How far `date` is from `now`, in the largest unit that fits and no finer
/// than `granularity`: `(count, unit, future)`. A distance below the
/// granularity is `(0, granularity, false)`, which a template says as "now"
/// or "today".
pub fn relative(date: DateTime<Utc>, now: i64, granularity: &str) -> (i64, &'static str, bool) {
    const UNITS: [(&str, i64); 6] = [
        ("years", 365 * 86_400),
        ("months", 30 * 86_400),
        ("days", 86_400),
        ("hours", 3_600),
        ("minutes", 60),
        ("seconds", 1),
    ];
    let diff = date.timestamp() - now;
    let future = diff > 0;
    let distance = diff.abs();
    let finest = UNITS
        .iter()
        .position(|(name, _)| *name == granularity)
        .unwrap_or(4);
    for (i, (name, size)) in UNITS.iter().enumerate() {
        if i > finest {
            break;
        }
        if distance >= *size {
            return (distance / size, name, future);
        }
    }
    (0, UNITS[finest].0, false)
}

/// The seconds a relative date's text stays true at `granularity`: what a
/// fragment cache would round the request time to.
pub fn granularity_seconds(granularity: &str) -> i64 {
    match granularity {
        "seconds" => 1,
        "hours" => 3_600,
        "days" | "months" | "years" => 86_400,
        _ => 60,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_word_trim_cuts_only_past_its_length() {
        let long = format!("one two three {}", "word ".repeat(10_000));
        assert_eq!(
            trim_text(&long, 2, Unit::Words, "…"),
            ("one two…".to_string(), true)
        );
        assert_eq!(
            trim_text("one two", 2, Unit::Words, "…"),
            ("one two".to_string(), false)
        );
        assert!(!trim_text("one two three", 3, Unit::Words, "…").1);
    }

    #[test]
    fn an_integer_keeps_every_digit() {
        assert_eq!(
            integer(9_007_199_254_740_993, true, "en"),
            "9,007,199,254,740,993"
        );
        assert_eq!(integer(-1234, false, "de"), "-1234");
        assert_eq!(integer(-1234567, true, "de"), "-1.234.567");
    }

    #[test]
    fn a_trim_ends_at_a_word_boundary_with_the_ellipsis() {
        let (cut, trimmed) = trim_text("The quick brown fox jumps", 12, Unit::Characters, "…");
        assert!(trimmed);
        assert_eq!(cut, "The quick…");
        assert_eq!(
            trim_text("The quick brown", 9, Unit::Characters, "…").0,
            "The quick…"
        );
        assert_eq!(
            trim_text("short", 50, Unit::Characters, "…"),
            ("short".into(), false)
        );
        assert_eq!(
            trim_text("one two three four", 2, Unit::Words, "…").0,
            "one two…"
        );
        // One word longer than the length is cut rather than lost.
        assert_eq!(
            trim_text("Donaudampfschiff", 5, Unit::Characters, "…").0,
            "Donau…"
        );
    }

    #[test]
    fn trimmed_markup_stays_balanced() {
        let html = "<p>One <strong>two three</strong> four</p><p>five</p>";
        let (cut, trimmed) = trim_html(html, 9, Unit::Characters, "…");
        assert!(trimmed);
        assert_eq!(cut, "<p>One <strong>two…</strong></p>");
        let (cut, _) = trim_html(html, 3, Unit::Words, "…");
        // The cut falls at the end of the inline element: the ellipsis follows it.
        assert_eq!(cut, "<p>One <strong>two three</strong>…</p>");
        assert_eq!(
            trim_html(html, 100, Unit::Characters, "…"),
            (html.to_string(), false)
        );
        // An entity counts as one character and is never split.
        let (cut, _) = trim_html("<p>a &amp; b c d</p>", 5, Unit::Characters, "…");
        assert_eq!(cut, "<p>a &amp; b…</p>");
        // A void element needs no end tag.
        let (cut, _) = trim_html("<p>a<br>b c d e</p>", 3, Unit::Characters, "…");
        assert_eq!(cut, "<p>a<br>b…</p>");
    }

    #[test]
    fn numbers_follow_the_locale() {
        assert_eq!(number(1_234_567.891, Some(2), true, "en"), "1,234,567.89");
        assert_eq!(number(1_234_567.891, Some(2), true, "de"), "1.234.567,89");
        assert_eq!(
            number(1_234_567.0, None, true, "fr"),
            "1\u{202f}234\u{202f}567"
        );
        assert_eq!(number(-1234.0, Some(0), true, "en"), "-1,234");
        assert_eq!(number(1234.0, Some(0), false, "en"), "1234");
        assert_eq!(compact(1_234.0, 1, "en"), "1.2k");
        assert_eq!(compact(1_000.0, 1, "en"), "1k");
        assert_eq!(compact(3_400_000.0, 1, "de"), "3,4M");
        assert_eq!(compact(999.0, 1, "en"), "999");
        assert_eq!(percent(0.256, 1, true, "en"), "25.6%");
        assert_eq!(percent(25.0, 0, false, "de"), "25\u{a0}%");
        assert_eq!(currency(1234.5, "USD", 2, true, "en"), "$1,234.50");
        assert_eq!(currency(1234.5, "EUR", 2, true, "de"), "1.234,50\u{a0}€");
        assert_eq!(currency(-5.0, "CHF", 2, false, "en"), "-CHF\u{a0}5.00");
        assert_eq!(currency(5.0, "XYZ", 0, true, "en"), "XYZ\u{a0}5");
    }

    #[test]
    fn dates_parse_in_every_stored_shape() {
        let (d, time) = parse_date(&serde_json::json!("2030-01-15")).unwrap();
        assert!(!time);
        assert_eq!(iso(d, time), "2030-01-15");
        let (d, time) = parse_date(&serde_json::json!(1_894_708_800)).unwrap();
        assert_eq!(iso(d, time), "2030-01-15T12:00:00Z");
        assert!(parse_date(&serde_json::json!({ "value": "2030-01-15T09:30" })).is_some());
        assert!(parse_date(&serde_json::json!("soon")).is_none());
    }

    #[test]
    fn date_presets_and_patterns_follow_the_locale() {
        let (d, _) = parse_date(&serde_json::json!(1_894_708_800)).unwrap();
        assert_eq!(preset(d, "long", "en"), "January 15, 2030");
        assert_eq!(preset(d, "medium", "en"), "Jan 15, 2030");
        assert_eq!(preset(d, "short", "en"), "1/15/2030");
        assert_eq!(preset(d, "short", "de"), "15.01.2030");
        assert_eq!(preset(d, "long", "de"), "15. Januar 2030");
        assert_eq!(
            custom(d, "D MMMM YYYY, HH:mm", "en"),
            "15 January 2030, 12:00"
        );
        assert!(valid_pattern("DD/MM/YYYY"));
        assert!(!valid_pattern("DD/MM/YYYY at HH"));
    }

    #[test]
    fn relative_dates_stop_at_their_granularity() {
        let (d, _) = parse_date(&serde_json::json!(1_000_000)).unwrap();
        assert_eq!(
            relative(d, 1_000_000 + 3 * 86_400 + 5, "minutes"),
            (3, "days", false)
        );
        assert_eq!(
            relative(d, 1_000_000 - 7_200, "minutes"),
            (2, "hours", true)
        );
        assert_eq!(
            relative(d, 1_000_000 + 30, "minutes"),
            (0, "minutes", false)
        );
        assert_eq!(
            relative(d, 1_000_000 + 3_600 * 5, "days"),
            (0, "days", false)
        );
    }

    /// Each outermost table gets one box, named by its own caption; a
    /// nested table rides inside its parent's box, an unclosed table runs to
    /// the end, and text with no table is returned untouched.
    #[test]
    fn only_outermost_tables_get_a_box_named_by_their_own_caption() {
        let boxed = |name: &str, table: &str| {
            format!(
                "<div class=\"table-scroll\" tabindex=\"0\" role=\"region\" aria-label=\"{name}\">{table}</div>"
            )
        };
        let inner = "<table><caption>Inner</caption><tbody><tr><td>x</td></tr></tbody></table>";
        let nested = format!("<table><tbody><tr><td>{inner}</td></tr></tbody></table>");
        let captioned = "<table class=\"t\"><caption>Tides <em>&amp; winds</em></caption></table>";
        let cases: Vec<(String, String)> = vec![
            (
                "<p>No table, <tbody> or <tablex>.</p>".into(),
                "<p>No table, <tbody> or <tablex>.</p>".into(),
            ),
            (captioned.into(), boxed("Tides &amp; winds", captioned)),
            (nested.clone(), boxed("Table", &nested)),
            (
                format!("<p>a</p>{inner}<p>b</p>{nested}"),
                format!(
                    "<p>a</p>{}<p>b</p>{}",
                    boxed("Inner", inner),
                    boxed("Table", &nested)
                ),
            ),
            (
                "<table><tr><td>open".into(),
                boxed("Table", "<table><tr><td>open"),
            ),
            (
                "<table><caption>Naïve café</caption></table>".into(),
                boxed("Naïve café", "<table><caption>Naïve café</caption></table>"),
            ),
        ];
        for (html, want) in cases {
            assert_eq!(scroll_tables(html.clone()), want, "{html}");
        }
        // Deep nesting is one box around the whole of it.
        let deep = format!(
            "{}{}",
            "<table><tr><td>".repeat(500),
            "</td></tr></table>".repeat(500)
        );
        assert_eq!(scroll_tables(deep.clone()), boxed("Table", &deep));
    }
}
