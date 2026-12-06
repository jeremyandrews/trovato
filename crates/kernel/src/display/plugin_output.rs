//! A plugin's `tap_item_view` output, made safe to print.
//!
//! A view tap may answer with a render element, which the theme draws as
//! any other, or with a string of HTML. That string used to reach the page
//! as it came (`docs/design/display.md`, "What exists today", raw plugin
//! view output): a plugin could put a `<script>` or an `onclick` on every
//! item page. Now it is cleaned with [`Policy::Display`] before any template
//! sees it.
//!
//! Structured data survives: each `<script type="application/ld+json">`
//! block is taken out before cleaning, parsed as JSON (a block that does
//! not parse is dropped with a warning), and printed again from the parsed
//! value with `<`, `>` and `&` escaped as JSON escapes, so it cannot close
//! its element. The blocks follow the cleaned markup, in their order.

use std::sync::LazyLock;

use crate::content::{FilterPipeline, Policy};

/// A JSON-LD block, its attributes in any order and case.
static JSON_LD: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
    regex::Regex::new(
        r#"(?is)<script\b[^>]*\btype\s*=\s*(?:"application/ld\+json"|'application/ld\+json'|application/ld\+json)[^>]*>(.*?)</script\s*>"#,
    )
    .ok()
});

/// `html`, a plugin's view output, cleaned: its markup through
/// [`Policy::Display`], its JSON-LD blocks reprinted after it.
pub fn sanitize(html: &str) -> String {
    let Some(pattern) = JSON_LD.as_ref() else {
        return FilterPipeline::sanitize(Policy::Display, html);
    };
    let mut blocks = Vec::new();
    for capture in pattern.captures_iter(html) {
        let body = capture.get(1).map_or("", |m| m.as_str());
        match serde_json::from_str::<serde_json::Value>(body) {
            Ok(value) => blocks.push(json_ld_block(&value)),
            Err(e) => {
                tracing::warn!(error = %e, "a plugin's JSON-LD block does not parse; dropped");
            }
        }
    }
    let markup = pattern.replace_all(html, "");
    let mut out = FilterPipeline::sanitize(Policy::Display, &markup);
    for block in blocks {
        out.push_str(&block);
    }
    out
}

/// One JSON-LD block printed from its parsed value, with every `<`, `>` and
/// `&` written as a JSON escape: the same data, and no way to end the
/// element early.
fn json_ld_block(value: &serde_json::Value) -> String {
    let json = value
        .to_string()
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026");
    format!("<script type=\"application/ld+json\">{json}</script>")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_script_and_an_inline_handler_are_removed() {
        let out = sanitize(r#"<p onclick="steal()">Hello</p><script>alert(1)</script>"#);
        assert_eq!(out, "<p>Hello</p>");
    }

    #[test]
    fn structured_data_survives_reprinted() {
        let out = sanitize(
            r#"<div class="seo-metadata" hidden data-og-type="article"></div><script type="application/ld+json">{"@type":"Article","headline":"A </script><script>alert(1)</script>"}</script>"#,
        );
        assert!(
            out.starts_with(r#"<div class="seo-metadata" hidden="" data-og-type="article"></div>"#)
                || out.starts_with(
                    r#"<div class="seo-metadata" hidden data-og-type="article"></div>"#
                ),
            "{out}"
        );
        // The first block ends at its first `</script>`, so it does not
        // parse and is dropped; the stray script after it is removed too.
        assert!(!out.contains("alert"), "{out}");
    }

    #[test]
    fn a_valid_block_is_printed_from_its_value() {
        let out = sanitize(
            r#"<script type='application/ld+json'>{"headline": "a <b> & c"}</script><p>x</p>"#,
        );
        assert_eq!(
            out,
            r#"<p>x</p><script type="application/ld+json">{"headline":"a \u003cb\u003e \u0026 c"}</script>"#
        );
    }

    #[test]
    fn a_form_a_style_and_a_target_are_removed() {
        let out = sanitize(
            r#"<form action="/x"><input name="a"></form><a href="/y" target="_blank" rel="nofollow evil" style="color:red">y</a>"#,
        );
        assert!(!out.contains("form") && !out.contains("input"), "{out}");
        assert!(!out.contains("style") && !out.contains("target"), "{out}");
        assert!(out.contains(r#"rel="nofollow""#), "{out}");
    }

    #[test]
    fn display_markup_is_kept() {
        let html = r#"<picture><source srcset="/a.avif 1x" type="image/avif"><img src="/a.jpg" alt="A" width="10" height="5" decoding="async"></picture><button type="button" aria-expanded="false" data-behaviour="tabs">B</button><time datetime="2026-01-01">Jan</time>"#;
        let out = sanitize(html);
        assert!(
            out.contains("<picture><source srcset=\"/a.avif 1x\" type=\"image/avif\">"),
            "{out}"
        );
        assert!(out.contains("decoding=\"async\""), "{out}");
        assert!(out.contains("aria-expanded=\"false\""), "{out}");
        assert!(out.contains("data-behaviour=\"tabs\""), "{out}");
        assert!(out.contains("<time datetime=\"2026-01-01\">"), "{out}");
    }

    /// The view output of the plugins in this tree that answer with a
    /// string, as they write it: every tag, class, link and relation kept.
    #[test]
    fn the_in_tree_plugins_output_keeps_its_markup() {
        let book = "<nav class=\"book-nav\" aria-label=\"Book\">\n<ol class=\"book-nav__trail\">\n<li><a href=\"/item/1\">Root</a></li>\n</ol>\n<ul class=\"book-nav__links\">\n<li class=\"book-nav__prev\"><a rel=\"prev\" href=\"/item/2\">&larr; Back</a></li>\n<li class=\"book-nav__up\"><a rel=\"up\" href=\"/item/1\">&uarr; Root</a></li>\n<li class=\"book-nav__next\"><a rel=\"next\" href=\"/item/3\">On &rarr;</a></li>\n</ul>\n</nav>\n";
        let out = sanitize(book);
        for kept in [
            "<nav class=\"book-nav\" aria-label=\"Book\">",
            "<ol class=\"book-nav__trail\">",
            "<a href=\"/item/1\">Root</a>",
            "<a rel=\"prev\" href=\"/item/2\">",
            "<a rel=\"up\" href=\"/item/1\">",
            "<a rel=\"next\" href=\"/item/3\">",
        ] {
            assert!(out.contains(kept), "{kept} in {out}");
        }

        let series = "<nav class=\"series-nav\" aria-label=\"Series navigation\"><p class=\"series-nav__position\">Part 1 of 2 in the series <strong class=\"series-nav__title\">S</strong></p><ul class=\"series-nav__links\"><li class=\"series-nav__item\"><a href=\"/item/2\">Two</a></li></ul></nav>";
        assert_eq!(sanitize(series), series);

        let seo = r#"<div class="seo-metadata" hidden data-description="A &amp; B" data-og-type="article"></div><script type="application/ld+json">{"@context":"https://schema.org","@type":"Article","headline":"T"}</script>"#;
        let out = sanitize(seo);
        assert!(out.contains(r#"data-description="A &amp; B""#), "{out}");
        assert!(out.contains(r#"data-og-type="article""#), "{out}");
        assert!(out.contains(r#""@type":"Article""#), "{out}");
        assert!(out.contains(r#""headline":"T""#), "{out}");
    }

    #[test]
    fn an_iframe_is_removed() {
        let out = sanitize(r#"<iframe src="https://example.com/x"></iframe><p>y</p>"#);
        assert_eq!(out, "<p>y</p>");
    }

    #[test]
    fn a_control_still_names_its_panel_after_cleaning() {
        let out = sanitize(
            r##"<button type="button" aria-controls="panel" aria-describedby="hint display-note">Open</button><div id="panel">P</div><p id="hint">H</p><a href="#panel">to panel</a>"##,
        );
        assert!(out.contains(r#"aria-controls="display-panel""#), "{out}");
        assert!(
            out.contains(r#"aria-describedby="display-hint display-note""#),
            "{out}"
        );
        assert!(out.contains(r#"<div id="display-panel">"#), "{out}");
        assert!(out.contains(r##"<a href="#display-panel""##), "{out}");
    }
}
