//! Anchors for a rendered page's second and third level headings.
//!
//! An `h2` or `h3` without an `id` gets one made from its text, so a reader
//! can link to a section and a page's "On this page" list can point at it.
//! The markup is read after the sanitizer (or the templates) wrote it, a
//! whole tag at a time with quoted attribute values honoured, so a `<h2>`
//! written inside an attribute or a script is never taken for a heading, and
//! the new attribute is always inserted straight after the tag's name.
//!
//! The ids are chosen for the item ([`anchor_headings`]) before the page
//! around it is drawn, since its "On this page" tile lists them; the finished
//! page is then checked once ([`settle`]), so an id a form field or a tile
//! beside the item also has is renamed rather than shared.

use std::collections::{HashMap, HashSet};
use std::sync::LazyLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

/// One `h2` or `h3` of a page, as the "On this page" list draws it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heading {
    /// 2 or 3.
    pub level: u8,
    /// The heading's `id`, its own or the one given here.
    pub id: String,
    /// The heading's text, without markup. Text, not HTML: a template escapes it.
    pub text: String,
    /// Whether the id was given here, so [`settle`] may change it.
    #[serde(skip)]
    pub given: bool,
}

/// A comment, or a whole start or end tag with its attributes.
// A literal pattern, so the `expect` can only fail in development.
#[allow(clippy::expect_used)]
static TAG: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"(?s)<!--.*?-->|<(/?)([A-Za-z][A-Za-z0-9-]*)((?:\s+[^\s"'>/=]+(?:\s*=\s*(?:"[^"]*"|'[^']*'|[^\s"'=<>`]+))?)*)\s*/?>"#,
    )
    .expect("the tag pattern is valid")
});

/// One attribute of a start tag.
// A literal pattern, so the `expect` can only fail in development.
#[allow(clippy::expect_used)]
static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"([^\s"'>/=]+)(?:\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s"'=<>`]+)))?"#)
        .expect("the attribute pattern is valid")
});

/// Elements whose content is text, not markup, until their end tag.
const RAW_TEXT: &[&str] = &[
    "script", "style", "noscript", "iframe", "noembed", "noframes", "xmp", "textarea", "title",
];

/// A heading found in the markup.
struct Found {
    level: u8,
    /// Where its tag name ends: a new `id` goes here.
    name_end: usize,
    id: Option<String>,
    inner: (usize, usize),
}

/// Every `h2` and `h3` of `html`, and every `id` any element of it has.
fn scan(html: &str) -> (Vec<Found>, Vec<String>) {
    let mut found = Vec::new();
    let mut ids = Vec::new();
    let mut open: Option<Found> = None;
    let mut raw_text: Option<String> = None;
    for tag in TAG.captures_iter(html) {
        let (Some(name), Some(whole)) = (tag.get(2), tag.get(0)) else {
            continue;
        };
        let name = name.as_str().to_ascii_lowercase();
        let closing = tag.get(1).is_some_and(|m| !m.as_str().is_empty());
        if let Some(element) = &raw_text {
            if closing && name == *element {
                raw_text = None;
            }
            continue;
        }
        if closing {
            if let Some(mut heading) = open.take_if(|_| is_heading(&name)) {
                heading.inner.1 = whole.start();
                found.push(heading);
            }
            continue;
        }
        if RAW_TEXT.contains(&name.as_str()) {
            raw_text = Some(name);
            continue;
        }
        let id = tag.get(3).and_then(|attributes| id_of(attributes.as_str()));
        ids.extend(id.clone());
        let level = match name.as_str() {
            "h2" => 2,
            "h3" => 3,
            _ => continue,
        };
        open = Some(Found {
            level,
            name_end: whole.start() + 3,
            id,
            inner: (whole.end(), whole.end()),
        });
    }
    (found, ids)
}

/// `html` with an `id` on every `h2` and `h3` that had none, and every `h2`
/// and `h3` in document order.
pub fn anchor_headings(html: &str) -> (String, Vec<Heading>) {
    let (found, ids) = scan(html);
    let mut taken: HashSet<String> = ids.into_iter().collect();
    let mut out = String::with_capacity(html.len() + found.len() * 16);
    let mut copied = 0;
    let mut headings = Vec::with_capacity(found.len());
    for (n, heading) in found.into_iter().enumerate() {
        let text = crate::content::page_meta::text_of(&html[heading.inner.0..heading.inner.1]);
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        let given = heading.id.is_none();
        let id = match heading.id {
            Some(id) => id,
            None => {
                let id = unique(&slug(&text, n + 1), &mut taken);
                out.push_str(&html[copied..heading.name_end]);
                out.push_str(" id=\"");
                out.push_str(&id);
                out.push('"');
                copied = heading.name_end;
                id
            }
        };
        headings.push(Heading {
            level: heading.level,
            id,
            text,
            given,
        });
    }
    out.push_str(&html[copied..]);
    (out, headings)
}

/// `page` with each id [`anchor_headings`] gave that another element of the
/// finished page also has (a form field in a tile, say) renamed, in the
/// heading and in every link to it.
pub fn settle(page: &str, headings: &[Heading]) -> String {
    let (_, ids) = scan(page);
    let mut count: HashMap<&str, usize> = HashMap::new();
    for id in &ids {
        *count.entry(id.as_str()).or_default() += 1;
    }
    let mut taken: HashSet<String> = ids.iter().cloned().collect();
    let mut page = page.to_string();
    for heading in headings
        .iter()
        .filter(|h| h.given && count.get(h.id.as_str()) > Some(&1))
    {
        let renamed = unique(&heading.id, &mut taken);
        let (level, id) = (heading.level, &heading.id);
        page = page
            .replacen(
                &format!("<h{level} id=\"{id}\""),
                &format!("<h{level} id=\"{renamed}\""),
                1,
            )
            .replace(&format!("href=\"#{id}\""), &format!("href=\"#{renamed}\""));
    }
    page
}

fn is_heading(name: &str) -> bool {
    matches!(name, "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
}

/// The `id` among a start tag's attributes, when it has a non empty one, as
/// the browser reads it (entities decoded).
fn id_of(attributes: &str) -> Option<String> {
    ATTRIBUTE
        .captures_iter(attributes)
        .find_map(|a| {
            a.get(1)?.as_str().eq_ignore_ascii_case("id").then(|| {
                [a.get(2), a.get(3), a.get(4)]
                    .into_iter()
                    .flatten()
                    .next()
                    .map(|v| crate::content::page_meta::text_of(v.as_str()))
            })?
        })
        .filter(|id| !id.is_empty())
}

/// A readable id from heading text: ASCII, lowercase, words joined by single
/// hyphens, everything else dropped; `section-<n>` when nothing is left.
fn slug(text: &str, n: usize) -> String {
    let folded = deunicode::deunicode(text).to_ascii_lowercase();
    let words: Vec<String> = folded
        .split(|c: char| c.is_whitespace() || c == '-' || c == '_')
        .map(|word| word.chars().filter(char::is_ascii_alphanumeric).collect())
        .filter(|word: &String| !word.is_empty())
        .collect();
    if words.is_empty() {
        format!("section-{n}")
    } else {
        words.join("-")
    }
}

/// `id`, or `id-2`, `id-3` and so on: the first not in `taken`, which is
/// then taken.
fn unique(id: &str, taken: &mut HashSet<String>) -> String {
    let mut chosen = id.to_string();
    let mut n = 1;
    while taken.contains(&chosen) {
        n += 1;
        chosen = format!("{id}-{n}");
    }
    taken.insert(chosen.clone());
    chosen
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn ids(html: &str) -> Vec<String> {
        anchor_headings(html).1.into_iter().map(|h| h.id).collect()
    }

    #[test]
    fn a_heading_without_an_id_gets_one_from_its_text() {
        for (html, want) in [
            ("<h2>Getting started</h2>", vec!["getting-started"]),
            ("<h3>  Step   two:  build!  </h3>", vec!["step-two-build"]),
            ("<h2>Perché usarlo così</h2>", vec!["perche-usarlo-cosi"]),
            ("<h2>Città e qualità</h2>", vec!["citta-e-qualita"]),
            ("<h2>step-by-step</h2>", vec!["step-by-step"]),
            ("<h2>!!!</h2><h3></h3>", vec!["section-1", "section-2"]),
            (
                "<h2>Setup</h2><h3>Setup</h3><h2>Setup</h2>",
                vec!["setup", "setup-2", "setup-3"],
            ),
        ] {
            assert_eq!(ids(html), want, "{html}");
        }
    }

    #[test]
    fn an_existing_id_is_kept_and_never_given_again() {
        let (html, headings) = anchor_headings(
            r#"<h2 class="x" id="mine">Mine</h2><h3>Mine</h3><p id="install">x</p><h2>Install</h2><h3 id="a&amp;b">A</h3>"#,
        );
        assert_eq!(
            html,
            r#"<h2 class="x" id="mine">Mine</h2><h3 id="mine-2">Mine</h3><p id="install">x</p><h2 id="install-2">Install</h2><h3 id="a&amp;b">A</h3>"#
        );
        assert_eq!(headings[0].id, "mine");
        assert!(!headings[0].given && headings[1].given);
        assert_eq!(headings[3].id, "a&b", "as the browser reads it");
    }

    #[test]
    fn only_second_and_third_level_headings_are_anchored() {
        let (html, headings) = anchor_headings("<h1>A</h1><h2>B</h2><h4>C</h4><h3>D</h3>");
        assert_eq!(
            html,
            r#"<h1>A</h1><h2 id="b">B</h2><h4>C</h4><h3 id="d">D</h3>"#
        );
        let levels: Vec<(u8, &str, &str)> = headings
            .iter()
            .map(|h| (h.level, h.id.as_str(), h.text.as_str()))
            .collect();
        assert_eq!(levels, vec![(2, "b", "B"), (3, "d", "D")]);
    }

    /// The id comes from the text a reader sees, never from markup, and a
    /// heading spelt inside an attribute, a script or a `noscript` is not a
    /// heading.
    #[test]
    fn ids_are_built_from_text_never_from_markup() {
        let (html, headings) = anchor_headings(concat!(
            r#"<img alt="<h2>x</h2>"><h2><em class="a">Use</em> &lt;b&gt; &amp; "q"</h2>"#,
            r#"<script>let s = "<h3>no</h3>";</script><noscript><h2>No</h2></noscript>"#,
            r#"<h3 title='a>b'>T</h3>"#,
        ));
        assert_eq!(
            html,
            concat!(
                r#"<img alt="<h2>x</h2>"><h2 id="use-b-q"><em class="a">Use</em> &lt;b&gt; &amp; "q"</h2>"#,
                r#"<script>let s = "<h3>no</h3>";</script><noscript><h2>No</h2></noscript>"#,
                r#"<h3 id="t" title='a>b'>T</h3>"#,
            )
        );
        assert_eq!(headings[0].text, r#"Use <b> & "q""#);
        assert_eq!(headings.len(), 2);
    }

    #[test]
    fn a_page_without_headings_is_unchanged() {
        let html = "<p>Nothing <a href=\"/x\">here</a>.</p>";
        assert_eq!(anchor_headings(html), (html.to_string(), Vec::new()));
    }

    /// The finished page has a form field `password` beside the item: the
    /// heading given that id is renamed, and its contents link with it; an
    /// author's own id is left alone.
    #[test]
    fn an_id_another_element_of_the_page_has_is_renamed() {
        let (item, headings) =
            anchor_headings(r#"<h2>Password</h2><h2 id="mine">Mine</h2><h2>Other</h2>"#);
        let page = format!(
            r##"<main>{item}</main><a href="#password">Password</a><input id="password"><p id="mine"></p>"##
        );
        assert_eq!(
            settle(&page, &headings),
            r##"<main><h2 id="password-2">Password</h2><h2 id="mine">Mine</h2><h2 id="other">Other</h2></main><a href="#password-2">Password</a><input id="password"><p id="mine"></p>"##
        );
    }
}
