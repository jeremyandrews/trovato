//! A venue's details for themes: the per site variable `venue`
//! (`docs/design/themes.md`, "Locanda"), read into a plain view.
//!
//! The settings schema has no free text or URL kind, so a theme that shows
//! an address, opening hours or a booking link reads them from this one
//! `site_config` value. Every string in the view reaches a template as text
//! for autoescaping; the addresses it builds are percent encoded here, and a
//! booking link that is not a local path or an `http(s)` address is dropped.

use serde::Serialize;
use serde_json::Value;

/// What a theme may show of a venue; each part left out when the site gives
/// nothing usable for it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Venue {
    /// The key facts line.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub facts: Option<String>,
    /// The address, with its map links.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub address: Option<Address>,
    /// The phone number, with its call and message links.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phone: Option<Phone>,
    /// The opening hours, in the order given.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub hours: Vec<Hours>,
    /// The booking link.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub book: Option<Book>,
}

/// The address's lines and the two map addresses for it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Address {
    /// The address's lines, each as given.
    pub lines: Vec<String>,
    /// Directions in Apple Maps.
    pub apple_maps: String,
    /// A search in OpenStreetMap.
    pub openstreetmap: String,
}

/// The phone number as written, and its `tel:` and `sms:` addresses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Phone {
    /// The number as the site wrote it.
    pub text: String,
    /// The `tel:` address: a leading `+` and digits.
    pub tel: String,
    /// The `sms:` address: a leading `+` and digits.
    pub sms: String,
}

/// One row of opening hours.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Hours {
    /// The days the row covers, as written.
    pub days: String,
    /// The hours on those days, as written.
    pub time: String,
}

/// The booking link.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Book {
    /// The link's address: a local path or an `http(s)` address.
    pub href: String,
    /// A path on this site, which a template prefixes with the page's
    /// language.
    pub local: bool,
    /// `None` is the theme's own translated "Book".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl Venue {
    /// The view of `value` (the `venue` variable) for a page in `language`,
    /// or `None` when nothing in it is usable. A text may be a string or an
    /// object of language codes, read in `language`, then `default_language`,
    /// then the first by language code.
    pub fn read(value: &Value, language: &str, default_language: &str) -> Option<Self> {
        let text = |v: Option<&Value>| localized(v?, language, default_language);
        let venue = Self {
            facts: text(value.get("facts")),
            address: text(value.get("address")).and_then(|a| address(&a)),
            phone: text(value.get("phone")).and_then(|p| phone(&p)),
            hours: value
                .get("hours")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|row| {
                    Some(Hours {
                        days: text(row.get("days"))?,
                        time: text(row.get("time"))?,
                    })
                })
                .collect(),
            book: value.get("book").and_then(|book| {
                let (href, local) = book_href(&text(book.get("url"))?)?;
                Some(Book {
                    href,
                    local,
                    label: text(book.get("label")),
                })
            }),
        };
        (venue != Self::default()).then_some(venue)
    }
}

/// The trimmed, non-empty text `value` gives in `language`.
fn localized(value: &Value, language: &str, default_language: &str) -> Option<String> {
    let text = match value {
        Value::String(s) => Some(s.as_str()),
        Value::Object(by_language) => [language, default_language]
            .iter()
            .find_map(|code| by_language.get(*code))
            .or_else(|| by_language.values().next())
            .and_then(Value::as_str),
        _ => None,
    }?;
    let text = text.trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn address(text: &str) -> Option<Address> {
    let lines: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    // Every byte outside the unreserved set is encoded.
    let query = urlencoding::encode(&lines.join(", ")).into_owned();
    (!lines.is_empty()).then(|| Address {
        lines,
        apple_maps: format!("https://maps.apple.com/?daddr={query}"),
        openstreetmap: format!("https://www.openstreetmap.org/search?query={query}"),
    })
}

/// A number with at least three digits; its addresses keep a leading `+`
/// and the digits.
fn phone(text: &str) -> Option<Phone> {
    let digits: String = text.chars().filter(char::is_ascii_digit).collect();
    if digits.len() < 3 {
        return None;
    }
    let number = if text.starts_with('+') {
        format!("+{digits}")
    } else {
        digits
    };
    Some(Phone {
        text: text.to_string(),
        tel: format!("tel:{number}"),
        sms: format!("sms:{number}"),
    })
}

/// A local path (`/…`, never `//…`) or an `http(s)` address, and whether it
/// is local; anything else is no link. A control character is refused
/// anywhere, since a browser drops a tab or newline and `/\t/host` would be
/// `//host`.
fn book_href(url: &str) -> Option<(String, bool)> {
    if url.chars().any(char::is_control) {
        return None;
    }
    if url.starts_with('/') && !url.starts_with("//") && !url.contains('\\') {
        return Some((url.to_string(), true));
    }
    let parsed = url::Url::parse(url).ok()?;
    matches!(parsed.scheme(), "https" | "http").then(|| (parsed.to_string(), false))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_text_is_read_in_the_page_language_then_the_default_then_the_first() {
        let value = json!({ "it": "Prenota", "en": "Book", "de": "Buchen" });
        for (language, default, expected) in [
            ("it", "en", "Prenota"),
            ("el", "en", "Book"),
            ("el", "fr", "Buchen"),
        ] {
            assert_eq!(
                localized(&value, language, default).as_deref(),
                Some(expected)
            );
        }
        assert_eq!(localized(&json!("  "), "en", "en"), None);
        assert_eq!(localized(&json!(7), "en", "en"), None);
    }

    #[test]
    fn only_a_local_path_or_a_web_address_books() {
        for (url, expected) in [
            ("/book", Some(("/book", true))),
            (
                "https://example.com/book?x=1",
                Some(("https://example.com/book?x=1", false)),
            ),
            ("//elsewhere.example/book", None),
            ("/\\elsewhere.example", None),
            ("/\t/elsewhere.example", None),
            ("/\n/elsewhere.example", None),
            ("javascript:alert(1)", None),
            ("data:text/html,x", None),
            ("mailto:a@example.com", None),
        ] {
            let found = book_href(url);
            assert_eq!(
                found.as_ref().map(|(h, l)| (h.as_str(), *l)),
                expected,
                "{url}"
            );
        }
    }

    #[test]
    fn a_phone_number_keeps_its_plus_and_digits() {
        let phone = phone("+39 (0577) 000-000").unwrap();
        assert_eq!(phone.tel, "tel:+390577000000");
        assert_eq!(phone.sms, "sms:+390577000000");
        assert!(super::phone("ext. 12").is_none());
    }

    #[test]
    fn nothing_usable_is_no_venue() {
        assert_eq!(Venue::read(&json!({}), "en", "en"), None);
        assert_eq!(
            Venue::read(
                &json!({ "hours": [{ "days": "Monday" }], "book": { "url": "x" } }),
                "en",
                "en"
            ),
            None
        );
    }
}
