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
use std::ops::Range;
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

/// The classes of the tiles that list a page's headings (`services::tile`):
/// an "On this page" list and a section menu. Their links are the only ones
/// [`settle`] follows a renamed id with.
const CONTENTS_TILE_CLASSES: &[&str] = &["tile--page_contents", "tile--section_menu"];

/// A start or end tag of the markup, outside raw text.
struct Tag {
    /// Lowercase.
    name: String,
    closing: bool,
    whole: Range<usize>,
    /// Where its attributes are, relative to the markup.
    attributes: Range<usize>,
}

/// Every tag of `html` in order, skipping the content of raw text elements
/// (whose own start tag is still given).
fn tags(html: &str) -> impl Iterator<Item = Tag> + '_ {
    let mut raw_text: Option<String> = None;
    TAG.captures_iter(html).filter_map(move |tag| {
        let (name, whole) = (tag.get(2)?, tag.get(0)?);
        let name = name.as_str().to_ascii_lowercase();
        let closing = tag.get(1).is_some_and(|m| !m.as_str().is_empty());
        if let Some(element) = &raw_text {
            if closing && name == *element {
                raw_text = None;
            }
            return None;
        }
        if !closing && RAW_TEXT.contains(&name.as_str()) {
            raw_text = Some(name.clone());
        }
        Some(Tag {
            name,
            closing,
            whole: whole.range(),
            attributes: tag.get(3).map_or(whole.end()..whole.end(), |a| a.range()),
        })
    })
}

/// The value of attribute `name` of `tag`, where it is in `html` and as the
/// browser reads it (entities decoded), when it has a non empty one.
fn attribute(html: &str, tag: &Tag, name: &str) -> Option<(Range<usize>, String)> {
    let start = tag.attributes.start;
    ATTRIBUTE
        .captures_iter(&html[tag.attributes.clone()])
        .find_map(|a| {
            a.get(1)?.as_str().eq_ignore_ascii_case(name).then(|| {
                [a.get(2), a.get(3), a.get(4)]
                    .into_iter()
                    .flatten()
                    .next()
                    .map(|v| {
                        let range = start + v.start()..start + v.end();
                        (range, crate::content::page_meta::text_of(v.as_str()))
                    })
            })?
        })
        .filter(|(_, value)| !value.is_empty())
}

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
    for tag in tags(html) {
        if tag.closing {
            if let Some(mut heading) = open.take_if(|_| is_heading(&tag.name)) {
                heading.inner.1 = tag.whole.start;
                found.push(heading);
            }
            continue;
        }
        let id = attribute(html, &tag, "id").map(|(_, id)| id);
        ids.extend(id.clone());
        let level = match tag.name.as_str() {
            "h2" => 2,
            "h3" => 3,
            _ => continue,
        };
        open = Some(Found {
            level,
            name_end: tag.whole.start + 3,
            id,
            inner: (tag.whole.end, tag.whole.end),
        });
    }
    (found, ids)
}

/// `html` with an `id` on every `h2` and `h3` that had none, and every `h2`
/// and `h3` in document order.
pub fn anchor_headings(html: &str) -> (String, Vec<Heading>) {
    let (found, ids) = scan(html);
    let mut taken = Ids::new(ids);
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
                let id = taken.unique(&slug(&text, n + 1));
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
/// finished page also has (a form field in a tile, say) renamed: in the
/// heading, and in the links of the page's "On this page" tiles. Other links
/// to that id (a skip link to `main`, say) meant the other element and keep
/// it.
pub fn settle(page: String, headings: &[Heading]) -> String {
    if !headings.iter().any(|h| h.given) {
        return page;
    }
    let (_, ids) = scan(&page);
    let mut count: HashMap<&str, usize> = HashMap::new();
    for id in &ids {
        *count.entry(id.as_str()).or_default() += 1;
    }
    let shared: Vec<&Heading> = headings
        .iter()
        .filter(|h| h.given && count.get(h.id.as_str()) > Some(&1))
        .collect();
    if shared.is_empty() {
        return page;
    }
    let mut taken = Ids::new(ids.iter().cloned());
    // The heading still to rename for each shared id, and its new id.
    let mut renamed: HashMap<&str, (Option<u8>, String)> = shared
        .iter()
        .map(|h| (h.id.as_str(), (Some(h.level), taken.unique(&h.id))))
        .collect();
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    // How many `div`s deep the walk is inside an "On this page" tile.
    let mut in_contents = 0usize;
    for tag in tags(&page) {
        if tag.name == "div" {
            if tag.closing {
                in_contents = in_contents.saturating_sub(1);
            } else if in_contents > 0
                || attribute(&page, &tag, "class").is_some_and(|(_, class)| {
                    class
                        .split_whitespace()
                        .any(|c| CONTENTS_TILE_CLASSES.contains(&c))
                })
            {
                in_contents += 1;
            }
            continue;
        }
        if tag.closing {
            continue;
        }
        let level = match tag.name.as_str() {
            "h2" => 2,
            "h3" => 3,
            "a" if in_contents > 0 => {
                if let Some((range, href)) = attribute(&page, &tag, "href")
                    && let Some((_, new)) = href.strip_prefix('#').and_then(|id| renamed.get(id))
                {
                    edits.push((range, format!("#{new}")));
                }
                continue;
            }
            _ => continue,
        };
        if let Some((range, id)) = attribute(&page, &tag, "id")
            && let Some((wanted, new)) = renamed.get_mut(id.as_str())
            && *wanted == Some(level)
        {
            edits.push((range, new.clone()));
            *wanted = None;
        }
    }
    edits.sort_by_key(|(range, _)| range.start);
    let mut out = String::with_capacity(page.len() + edits.len() * 4);
    let mut copied = 0;
    for (range, value) in edits {
        out.push_str(&page[copied..range.start]);
        out.push_str(&value);
        copied = range.end;
    }
    out.push_str(&page[copied..]);
    out
}

/// The attributes whose value names ids, space separated.
const ID_REFERENCES: &[&str] = &[
    "aria-controls",
    "aria-labelledby",
    "aria-describedby",
    "aria-owns",
    "aria-activedescendant",
    "aria-details",
    "aria-errormessage",
    "aria-flowto",
    "for",
    "headers",
    "list",
];

/// `html` with every `id` it gives prefixed `prefix` (once: an id that
/// already starts with it is kept), and every attribute of it that names one
/// of those ids (`aria-controls` and the other ARIA references, `for`,
/// `headers`, `list`, and an `href` to `#` one) rewritten to match. A name
/// of an id `html` does not give is left alone: it means an element outside.
///
/// For markup the kernel drew, placed more than once on one page (a page
/// builder listing, see `content::page_builder`): each placement's prefix
/// keeps its ids its own.
pub(crate) fn prefix_ids(html: &str, prefix: &str) -> String {
    let (_, given) = scan(html);
    if given.is_empty() {
        return html.to_string();
    }
    let given: HashSet<String> = given.into_iter().collect();
    let with_prefix = |id: &str| {
        if id.starts_with(prefix) {
            id.to_string()
        } else {
            format!("{prefix}{id}")
        }
    };
    let mut edits: Vec<(Range<usize>, String)> = Vec::new();
    for tag in tags(html) {
        if tag.closing {
            continue;
        }
        let start = tag.attributes.start;
        for a in ATTRIBUTE.captures_iter(&html[tag.attributes.clone()]) {
            let (Some(name), Some(value)) = (
                a.get(1),
                [a.get(2), a.get(3), a.get(4)].into_iter().flatten().next(),
            ) else {
                continue;
            };
            let name = name.as_str().to_ascii_lowercase();
            let raw = value.as_str();
            let range = start + value.start()..start + value.end();
            let new = if name == "id" {
                (!raw.is_empty()).then(|| with_prefix(raw))
            } else if name == "href" {
                raw.strip_prefix('#')
                    .filter(|id| given.contains(&crate::content::page_meta::text_of(id)))
                    .map(|id| format!("#{}", with_prefix(id)))
            } else if ID_REFERENCES.contains(&name.as_str()) {
                let mut changed = false;
                let tokens: Vec<String> = raw
                    .split_ascii_whitespace()
                    .map(|id| {
                        if given.contains(&crate::content::page_meta::text_of(id)) {
                            changed = true;
                            with_prefix(id)
                        } else {
                            id.to_string()
                        }
                    })
                    .collect();
                changed.then(|| tokens.join(" "))
            } else {
                None
            };
            if let Some(new) = new {
                edits.push((range, new));
            }
        }
    }
    let mut out = String::with_capacity(html.len() + edits.len() * prefix.len());
    let mut copied = 0;
    for (range, value) in edits {
        out.push_str(&html[copied..range.start]);
        out.push_str(&value);
        copied = range.end;
    }
    out.push_str(&html[copied..]);
    out
}

/// The body of a page whose headings are listed only when something asks:
/// a gather page or a page a plugin draws, whose headings a section menu
/// tile may list. Asking for [`PageSections::headings`] anchors the body
/// once ([`anchor_headings`]); a page nothing asks of keeps its body exactly
/// as it was written, and does no work for it.
#[derive(Debug)]
pub struct PageSections {
    html: parking_lot::Mutex<String>,
    headings: std::sync::OnceLock<Vec<Heading>>,
}

impl PageSections {
    /// The body `html`, not yet read.
    pub fn new(html: String) -> Self {
        Self {
            html: parking_lot::Mutex::new(html),
            headings: std::sync::OnceLock::new(),
        }
    }

    /// The body's `h2` and `h3`, its headings given ids the first time this
    /// is asked.
    pub fn headings(&self) -> &[Heading] {
        self.headings.get_or_init(|| {
            let mut html = self.html.lock();
            let (anchored, headings) = anchor_headings(&html);
            *html = anchored;
            headings
        })
    }

    /// The body, anchored when its headings were asked for, and those
    /// headings, for [`settle`] once the page around it is drawn: `None`
    /// when nothing asked, and the body is as it came.
    pub fn into_parts(self) -> (String, Option<Vec<Heading>>) {
        (self.html.into_inner(), self.headings.into_inner())
    }
}

fn is_heading(name: &str) -> bool {
    matches!(name, "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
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

/// The ids of a page, and the next suffix to try for each id asked for, so
/// many headings with one text cost one lookup each, not one per earlier
/// heading.
struct Ids {
    taken: HashSet<String>,
    next: HashMap<String, usize>,
}

impl Ids {
    fn new(ids: impl IntoIterator<Item = String>) -> Self {
        Self {
            taken: ids.into_iter().collect(),
            next: HashMap::new(),
        }
    }

    /// `id`, or `id-2`, `id-3` and so on: the first not taken, which is
    /// then taken.
    fn unique(&mut self, id: &str) -> String {
        let n = self.next.entry(id.to_string()).or_insert(1);
        loop {
            let chosen = if *n == 1 {
                id.to_string()
            } else {
                format!("{id}-{n}")
            };
            *n += 1;
            if self.taken.insert(chosen.clone()) {
                return chosen;
            }
        }
    }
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
    fn prefixed_ids_keep_the_names_that_point_at_them() {
        let html = r##"<div id="rows" data-x="rows"><button aria-controls="rows panel outside" title="rows">b</button><a href="#rows">r</a><a href="#outside">o</a><a href="/p#rows">p</a><label for="f">l</label><input id="f"><p id="pb-kept">k</p></div>"##;
        assert_eq!(
            prefix_ids(html, "pb-"),
            r##"<div id="pb-rows" data-x="rows"><button aria-controls="pb-rows panel outside" title="rows">b</button><a href="#pb-rows">r</a><a href="#outside">o</a><a href="/p#rows">p</a><label for="pb-f">l</label><input id="pb-f"><p id="pb-kept">k</p></div>"##
        );
        assert_eq!(
            prefix_ids(html, "pb-2-"),
            r##"<div id="pb-2-rows" data-x="rows"><button aria-controls="pb-2-rows panel outside" title="rows">b</button><a href="#pb-2-rows">r</a><a href="#outside">o</a><a href="/p#rows">p</a><label for="pb-2-f">l</label><input id="pb-2-f"><p id="pb-2-pb-kept">k</p></div>"##
        );
        let none = "<p class=\"x\">no ids</p>";
        assert_eq!(prefix_ids(none, "pb-"), none);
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

    /// The finished page has a form field `password` beside the item and a
    /// skip link to `main-content`: each heading given one of those ids is
    /// renamed, and the "On this page" links with it, while the skip link
    /// still reaches `main` and an author's own id is left alone.
    #[test]
    fn an_id_another_element_of_the_page_has_is_renamed() {
        let (item, headings) = anchor_headings(
            r#"<h2>Password</h2><h2 id="mine">Mine</h2><h3>Main content</h3><h2>Other</h2>"#,
        );
        let page = format!(
            r##"<a href="#main-content">Skip</a><main id="main-content">{item}</main><div class="tile tile--page_contents tile--toc"><nav><div><a href="#password">Password</a></div><a href="#main-content">Main content</a></nav></div><a href="#password">Elsewhere</a><input id="password"><p id="mine"></p>"##
        );
        assert_eq!(
            settle(page, &headings),
            r##"<a href="#main-content">Skip</a><main id="main-content"><h2 id="password-2">Password</h2><h2 id="mine">Mine</h2><h3 id="main-content-2">Main content</h3><h2 id="other">Other</h2></main><div class="tile tile--page_contents tile--toc"><nav><div><a href="#password-2">Password</a></div><a href="#main-content-2">Main content</a></nav></div><a href="#password">Elsewhere</a><input id="password"><p id="mine"></p>"##
        );
    }

    /// A raw text element's own id counts: a heading "Body" beside a
    /// comment form's `<textarea id="body">` is renamed, not shared.
    #[test]
    fn the_id_of_a_raw_text_element_is_taken() {
        let (item, headings) = anchor_headings("<h2>Body</h2>");
        let page = format!(r#"{item}<textarea id="body"><h2 id="x">no</h2></textarea>"#);
        assert_eq!(
            settle(page, &headings),
            r#"<h2 id="body-2">Body</h2><textarea id="body"><h2 id="x">no</h2></textarea>"#
        );
        assert_eq!(
            ids(r#"<textarea id="body"></textarea><h2>Body</h2>"#),
            ["body-2"]
        );
    }

    /// A body nothing asks the headings of is left as written; asked once,
    /// it is anchored once, and asked again it gives the same list.
    #[test]
    fn a_page_body_is_anchored_only_when_its_headings_are_asked_for() {
        let body = "<h2>One</h2><h2 id=\"own\">Two</h2>".to_string();
        let untouched = PageSections::new(body.clone());
        assert_eq!(untouched.into_parts(), (body.clone(), None));

        let asked = PageSections::new(body);
        let ids: Vec<String> = asked.headings().iter().map(|h| h.id.clone()).collect();
        assert_eq!(ids, ["one", "own"]);
        assert_eq!(asked.headings().len(), 2);
        let (html, headings) = asked.into_parts();
        assert_eq!(html, "<h2 id=\"one\">One</h2><h2 id=\"own\">Two</h2>");
        assert_eq!(headings.map(|h| h.len()), Some(2));
    }

    /// A section menu's links follow a renamed id, as the "On this page"
    /// list's do.
    #[test]
    fn a_section_menu_follows_a_renamed_id() {
        let (item, headings) = anchor_headings("<h2>Search</h2>");
        let page = format!(
            r##"{item}<div class="tile tile--section_menu tile--bar"><nav><a href="#search">Search</a></nav></div><input id="search">"##
        );
        assert_eq!(
            settle(page, &headings),
            r##"<h2 id="search-2">Search</h2><div class="tile tile--section_menu tile--bar"><nav><a href="#search-2">Search</a></nav></div><input id="search">"##
        );
    }
}
