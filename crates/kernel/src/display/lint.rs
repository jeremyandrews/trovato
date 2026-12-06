//! The template lint: what a display template may print unescaped.
//!
//! A display template draws the tree the plan returned and decides nothing.
//! The tree's only raw HTML is a field's or a group's `html` (look output
//! and text format output, both made by the kernel), and the item page's
//! `plugin_output` is the plugin fragment after
//! [`super::plugin_output::sanitize`]. So a template under `lens/` (and,
//! as they arrive, `looks/` and `spreads/`) may use `safe` on those and on
//! nothing else, and may not turn autoescaping off. A template that breaks
//! the rule is not loaded: it is disabled with an error naming its file and
//! the line, and the page falls back to the next template in its
//! suggestions, never to a failed start.

use std::sync::LazyLock;

/// The template directories the lint applies to.
pub const LINTED_PREFIXES: &[&str] = &["lens/", "looks/", "spreads/"];

/// Whether the template `name` is a display template.
pub fn applies_to(name: &str) -> bool {
    LINTED_PREFIXES.iter().any(|p| name.starts_with(p))
}

/// `X | safe`, with any spacing, inside `{{ }}` or a tag.
static SAFE_USE: LazyLock<Option<regex::Regex>> =
    LazyLock::new(|| regex::Regex::new(r"([A-Za-z0-9_.\[\]]+)\s*\|\s*safe\b").ok());

/// What a template may not contain at all.
static FORBIDDEN: LazyLock<Option<regex::Regex>> =
    LazyLock::new(|| regex::Regex::new(r"\{%-?\s*(autoescape\s+false|filter\s+safe)\b").ok());

/// Whether `expression`, printed with `safe`, is one the tree vouches for:
/// a field's, group's or row's `html`, or the sanitised plugin fragment.
fn allowed(expression: &str) -> bool {
    if expression == "plugin_output" {
        return true;
    }
    let mut parts = expression.rsplit('.');
    let last = parts.next();
    let owner = parts.next();
    last == Some("html") && matches!(owner, Some("field" | "group" | "row"))
}

/// The Tera tags of `source` (`{{ ... }}` and `{% ... %}`), each with the
/// line it starts on, read as Tera reads them: a tag may span lines, a
/// string literal inside it may hold `}}` or `{#`, and a `{# ... #}` comment
/// outside any tag is skipped.
fn tags(source: &str) -> Vec<(usize, &str)> {
    let mut found = Vec::new();
    let bytes = source.as_bytes();
    let mut at = 0;
    while let Some(offset) = source[at..].find('{') {
        let start = at + offset;
        let close = match bytes.get(start + 1) {
            Some(b'{') => "}}",
            Some(b'%') => "%}",
            Some(b'#') => {
                at = source[start + 2..]
                    .find("#}")
                    .map_or(source.len(), |end| start + 2 + end + 2);
                continue;
            }
            _ => {
                at = start + 1;
                continue;
            }
        };
        // Find the closing delimiter outside any string literal.
        let mut end = None;
        let mut quote: Option<u8> = None;
        let mut k = start + 2;
        while k < bytes.len() {
            let b = bytes[k];
            match quote {
                Some(q) if b == q => quote = None,
                Some(_) => {}
                None if matches!(b, b'"' | b'\'' | b'`') => quote = Some(b),
                None if source[k..].starts_with(close) => {
                    end = Some(k + 2);
                    break;
                }
                None => {}
            }
            k += 1;
        }
        let end = end.unwrap_or(source.len());
        let line = source[..start].matches('\n').count() + 1;
        found.push((line, &source[start..end]));
        at = end;
    }
    found
}

/// Every breach of the rule in `source`, as `line N: message`; empty when
/// the template may be loaded. Comments are skipped; a tag that spans lines
/// is read whole.
pub fn check(source: &str) -> Vec<String> {
    let (Some(safe_use), Some(forbidden)) = (SAFE_USE.as_ref(), FORBIDDEN.as_ref()) else {
        return vec!["the template lint could not be built".to_string()];
    };
    let mut problems = Vec::new();
    for (number, tag) in tags(source) {
        for capture in safe_use.captures_iter(tag) {
            let expression = capture.get(1).map_or("", |m| m.as_str());
            if !allowed(expression) {
                problems.push(format!(
                    "line {number}: `{expression} | safe`: only a field's, group's or row's `html` and `plugin_output` may be printed unescaped"
                ));
            }
        }
        if forbidden.is_match(tag) {
            problems.push(format!(
                "line {number}: a display template may not turn escaping off"
            ));
        }
    }
    problems
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn the_tree_html_and_the_plugin_fragment_pass() {
        let source = "{% for part in region.items %}{% if part.group %}{{ part.group.html | safe }}{% else %}{{ part.field.html|safe }}{% endif %}{% endfor %}{{ plugin_output | safe }} {# SAFE: anything | safe here is a comment #}";
        assert!(check(source).is_empty(), "{:?}", check(source));
    }

    #[test]
    fn anything_else_unescaped_is_refused_with_its_line() {
        let source = "<p>\n{{ item.title | safe }}\n{{ children | safe }}</p>";
        let problems = check(source);
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].starts_with("line 2:"), "{problems:?}");
        assert!(problems[1].contains("children"), "{problems:?}");
    }

    #[test]
    fn turning_escaping_off_is_refused() {
        assert!(!check("{% autoescape false %}{{ x }}{% endautoescape %}").is_empty());
        assert!(!check("{% filter safe %}{{ x }}{% endfilter %}").is_empty());
    }

    #[test]
    fn a_tag_split_over_lines_is_read_whole() {
        assert!(!check("{{ item.title |\n safe }}").is_empty());
        assert!(!check("{% filter\n safe %}{{ x }}{% endfilter %}").is_empty());
    }

    #[test]
    fn a_comment_marker_in_a_string_hides_nothing() {
        let problems = check("{{ \"{#\" }}{{ item.title | safe }}{{ \"#}\" }}");
        assert_eq!(problems.len(), 1, "{problems:?}");
    }

    #[test]
    fn a_multi_line_comment_is_skipped() {
        assert!(check("{#\n {{ x | safe }}\n#}<p></p>").is_empty());
    }

    #[test]
    fn every_stock_display_template_passes() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates");
        let mut checked = 0;
        for prefix in LINTED_PREFIXES {
            let dir = root.join(prefix);
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|e| e == "html") {
                    let source = std::fs::read_to_string(&path).unwrap();
                    assert!(
                        check(&source).is_empty(),
                        "{}: {:?}",
                        path.display(),
                        check(&source)
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked >= 1, "no stock display template was found");
    }
}
