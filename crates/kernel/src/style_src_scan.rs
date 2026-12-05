//! BL-68's `style=`/`<style>` detection, shared by the build-time guard over
//! the source tree (`style_src_guard_tests.rs`) and the rendered-page test
//! over a live response (`tests/style_src_csp_test.rs`), so the two scan for
//! the same thing one way.
//!
//! A plain substring search for `style="` misses `style='...'`, an unquoted
//! `style=foo`, `style = "..."` and `STYLE="..."` — every one a browser
//! still treats as the attribute — and the same lowercase search for `<style`
//! misses `<STYLE>`; `data-style="..."` conversely matched that same
//! substring, a false positive on an attribute CSP has no opinion about.
//! `STYLE_ATTR` and `STYLE_TAG_OPEN` require the character before the name to
//! be whitespace, a closing quote or brace, or the start of the scanned text, which `-` is not, so
//! `data-style` no longer matches while every spelling above does.

// Each includer uses only part of this: the source guard never reads a live
// response, the rendered-page test never scans raw source.
#![allow(dead_code)]

use std::sync::LazyLock;

use regex::Regex;

#[allow(clippy::expect_used)]
static STYLE_ATTR: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?is)(?:^|[\s"'}/])style\s*="#).expect("STYLE_ATTR"));

#[allow(clippy::expect_used)]
static STYLE_TAG_OPEN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?is)<style(?:[\s>/]|$)"#).expect("STYLE_TAG_OPEN"));

#[allow(clippy::expect_used)]
static NONCE_ATTR: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?is)(?:^|\s)nonce\s*=\s*(?:"([^"]*)"|'([^']*)')"#).expect("NONCE_ATTR")
});

/// What a `<style>` element's `nonce` is checked against.
pub enum NonceContext<'a> {
    /// Scanning raw template or script source, not a live response: a
    /// `nonce` attribute's value (often a template expression, not a real
    /// nonce) can't be checked against anything, so its mere presence marks
    /// the element as intentionally dynamic, the author's responsibility.
    StaticSource,
    /// Scanning a live rendered response: a `<style>` needs exactly this
    /// nonce, taken from the response's own `style-src`. `None` means the
    /// response authorizes no nonce at all, so any `<style>` fails,
    /// regardless of what it claims — the same thing a browser does.
    LiveResponse(Option<&'a str>),
}

/// A `style=` attribute, or a `<style>` element whose nonce (if any) does not
/// satisfy `context`.
pub fn blocked_style(content: &str, context: &NonceContext<'_>) -> Vec<String> {
    let mut findings = Vec::new();
    if STYLE_ATTR.is_match(content) {
        findings.push("a style= attribute".to_string());
    }
    for m in STYLE_TAG_OPEN.find_iter(content) {
        let start = m.start();
        let tag_end = content[start..]
            .find('>')
            .map(|i| start + i)
            .unwrap_or(content.len());
        let tag = &content[start..tag_end];
        let nonce = NONCE_ATTR
            .captures(tag)
            .and_then(|c| c.get(1).or_else(|| c.get(2)))
            .map(|m| m.as_str());
        let authorized = match (context, nonce) {
            (NonceContext::StaticSource, Some(_)) => true,
            (NonceContext::StaticSource, None) => false,
            (NonceContext::LiveResponse(Some(allowed)), Some(n)) => n == *allowed,
            (NonceContext::LiveResponse(_), _) => false,
        };
        if !authorized {
            findings.push(format!("an un-nonced <style>: {tag}"));
        }
    }
    findings
}

/// `source` with its Tera expressions and statements removed: a function
/// argument named `style=` (`image_style_url(file=f, style=s)`) is template
/// code, not an attribute. Markup between statements is kept.
pub fn without_tera_code(source: &str) -> String {
    #[allow(clippy::expect_used)]
    static TERA_CODE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?s)\{\{.*?\}\}|\{%.*?%\}").expect("TERA_CODE"));
    TERA_CODE.replace_all(source, "").into_owned()
}

/// The `style-src` directive's `'nonce-...'` source, if the CSP header
/// carries one, as the bare value a `<style nonce="...">` attribute would
/// carry (without the `'nonce-` prefix or trailing `'`).
pub fn style_src_nonce(csp_header: &str) -> Option<String> {
    #[allow(clippy::expect_used)]
    static STYLE_SRC_NONCE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)style-src[^;]*'nonce-([^']+)'").expect("STYLE_SRC_NONCE")
    });
    STYLE_SRC_NONCE
        .captures(csp_header)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn every_spelling_of_a_style_attribute_is_caught() {
        for html in [
            r#"<div style="color:red">"#,
            r#"<div style='color:red'>"#,
            r#"<div style=color:red>"#,
            r#"<div STYLE="color:red">"#,
            r#"<div Style="color:red">"#,
            r#"<div style = "color:red">"#,
            r#"<b class="q"style="w">"#,
            r#"<div  style="color:red">"#,
        ] {
            assert!(
                !blocked_style(html, &NonceContext::StaticSource).is_empty(),
                "missed: {html}"
            );
        }
    }

    #[test]
    fn a_tera_function_argument_named_style_is_not_an_attribute() {
        let html =
            r#"<img src="{{ image_style_url(file=f, style=s) }}" alt="">{% if x %}<b>{% endif %}"#;
        assert!(blocked_style(&without_tera_code(html), &NonceContext::StaticSource).is_empty());
        let bad = r#"{% if x %}<b style="a">{% endif %}"#;
        assert_eq!(
            blocked_style(&without_tera_code(bad), &NonceContext::StaticSource).len(),
            1
        );
    }

    #[test]
    fn an_unrelated_data_style_attribute_is_not_a_style_attribute() {
        assert!(
            blocked_style(r#"<div data-style="chip">"#, &NonceContext::StaticSource).is_empty(),
            "data-style is not style"
        );
    }

    #[test]
    fn an_uppercase_style_element_is_still_a_style_element() {
        let findings = blocked_style(
            "<STYLE>body{color:red}</STYLE>",
            &NonceContext::StaticSource,
        );
        assert_eq!(findings.len(), 1, "{findings:?}");
    }

    #[test]
    fn a_live_style_tag_needs_the_responses_own_nonce_not_any_nonce() {
        let html = r#"<style nonce="abc123">body{color:red}</style>"#;
        assert!(
            blocked_style(html, &NonceContext::LiveResponse(Some("abc123"))).is_empty(),
            "the matching nonce is authorized"
        );
        assert_eq!(
            blocked_style(html, &NonceContext::LiveResponse(Some("other"))).len(),
            1,
            "a mismatched nonce is not authorized"
        );
        assert_eq!(
            blocked_style(html, &NonceContext::LiveResponse(None)).len(),
            1,
            "no nonce in style-src authorizes none in the markup either, whatever it claims"
        );
    }

    #[test]
    fn a_data_nonce_attribute_does_not_count_as_a_nonce() {
        let html = r#"<style data-nonce="abc123">body{color:red}</style>"#;
        assert_eq!(
            blocked_style(html, &NonceContext::LiveResponse(Some("abc123"))).len(),
            1,
            "data-nonce is not nonce"
        );
    }

    #[test]
    fn style_src_nonce_reads_the_directives_own_source() {
        assert_eq!(
            style_src_nonce("default-src 'self'; style-src 'self' 'nonce-xyz'; img-src 'self'"),
            Some("xyz".to_string())
        );
        assert_eq!(
            style_src_nonce("default-src 'self'; style-src 'self'; img-src 'self'"),
            None
        );
        assert_eq!(
            style_src_nonce("default-src 'self' 'nonce-wrong-directive'; style-src 'self'"),
            None,
            "a nonce on another directive does not authorize style-src"
        );
    }
}
