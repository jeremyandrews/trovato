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
static SAFE_USE: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
    regex::Regex::new(r"([A-Za-z0-9_.\[\]]+)\s*\|\s*safe\b").ok()
});

/// What a template may not contain at all.
static FORBIDDEN: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
    regex::Regex::new(r"\{%-?\s*(autoescape\s+false|filter\s+safe)\b").ok()
});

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

/// Every breach of the rule in `source`, as `line N: message`; empty when
/// the template may be loaded. Comments are skipped.
pub fn check(source: &str) -> Vec<String> {
    let (Some(safe_use), Some(forbidden)) = (SAFE_USE.as_ref(), FORBIDDEN.as_ref()) else {
        return vec!["the template lint could not be built".to_string()];
    };
    let mut problems = Vec::new();
    let mut in_comment = false;
    for (index, raw) in source.lines().enumerate() {
        // Drop `{# ... #}` comments, which may span lines.
        let mut line = String::new();
        let mut rest = raw;
        loop {
            if in_comment {
                match rest.find("#}") {
                    Some(end) => {
                        rest = &rest[end + 2..];
                        in_comment = false;
                    }
                    None => break,
                }
            } else {
                match rest.find("{#") {
                    Some(start) => {
                        line.push_str(&rest[..start]);
                        rest = &rest[start + 2..];
                        in_comment = true;
                    }
                    None => {
                        line.push_str(rest);
                        break;
                    }
                }
            }
        }
        let number = index + 1;
        for capture in safe_use.captures_iter(&line) {
            let expression = capture.get(1).map_or("", |m| m.as_str());
            if !allowed(expression) {
                problems.push(format!(
                    "line {number}: `{expression} | safe`: only a field's, group's or row's `html` and `plugin_output` may be printed unescaped"
                ));
            }
        }
        if forbidden.is_match(&line) {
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
