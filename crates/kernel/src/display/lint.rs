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

/// Any use of the `safe` filter.
static SAFE_ANYWHERE: LazyLock<Option<regex::Regex>> =
    LazyLock::new(|| regex::Regex::new(r"\|\s*safe\b").ok());

/// The one shape a `safe` print may take: a whole tag printing one plain
/// path, `{{ path | safe }}`.
static SAFE_PRINT: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
    regex::Regex::new(
        r"^\{\{-?\s*([A-Za-z_][A-Za-z0-9_]*(?:\.[A-Za-z_][A-Za-z0-9_]*)*)\s*\|\s*safe\s*-?\}\}$",
    )
    .ok()
});

/// A `for` loop and the path it walks.
static FOR_LOOP: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
    regex::Regex::new(r"^\{%-?\s*for\s+([A-Za-z_][A-Za-z0-9_]*)\s+in\s+([A-Za-z_][A-Za-z0-9_.]*)")
        .ok()
});

/// What a template may not contain at all.
static FORBIDDEN: LazyLock<Option<regex::Regex>> =
    LazyLock::new(|| regex::Regex::new(r"\{%-?\s*(autoescape\s+false|filter\s+safe)\b").ok());

/// Whether `expression`, printed with `safe`, is one the tree vouches for:
/// the sanitised plugin fragment, or the `html` of a field, group or row
/// reached through a loop variable that walks the display tree (`tree`
/// holds those variables).
fn allowed(expression: &str, tree: &std::collections::HashSet<String>) -> bool {
    if expression == "plugin_output" {
        return true;
    }
    let parts: Vec<&str> = expression.split('.').collect();
    match parts.as_slice() {
        [root, "html"] => tree.contains(*root),
        [root, "field" | "group" | "row", "html"] => tree.contains(*root),
        _ => false,
    }
}

/// The Tera tags of `source` (`{{ ... }}` and `{% ... %}`), each with the
/// line it starts on, read as Tera reads them: a tag may span lines, a
/// string literal inside it may hold `}}` or `{#`, and a `{# ... #}` comment
/// outside any tag is skipped. Each byte is read once.
fn tags(source: &str) -> Vec<(usize, &str)> {
    let bytes = source.as_bytes();
    let mut found = Vec::new();
    let mut line = 1;
    let mut k = 0;
    // Advance from `k` to `to`, counting the newlines passed.
    let skip = |k: &mut usize, to: usize, line: &mut usize| {
        *line += bytes[*k..to].iter().filter(|b| **b == b'\n').count();
        *k = to;
    };
    while k < bytes.len() {
        if bytes[k] != b'{' || k + 1 >= bytes.len() {
            let to = k + 1;
            skip(&mut k, to, &mut line);
            continue;
        }
        let close: &[u8] = match bytes[k + 1] {
            b'{' => b"}}",
            b'%' => b"%}",
            b'#' => {
                let to = find(bytes, k + 2, b"#}").map_or(bytes.len(), |end| end + 2);
                skip(&mut k, to, &mut line);
                continue;
            }
            _ => {
                let to = k + 1;
                skip(&mut k, to, &mut line);
                continue;
            }
        };
        // The closing delimiter outside any string literal.
        let start = k;
        let mut quote: Option<u8> = None;
        let mut end = bytes.len();
        let mut j = k + 2;
        while j < bytes.len() {
            let b = bytes[j];
            match quote {
                Some(q) if b == q => quote = None,
                Some(_) => {}
                None if matches!(b, b'"' | b'\'' | b'`') => quote = Some(b),
                None if bytes[j..].starts_with(close) => {
                    end = j + 2;
                    break;
                }
                None => {}
            }
            j += 1;
        }
        // Delimiters are ASCII, so `start` and `end` are char boundaries.
        found.push((line, source.get(start..end).unwrap_or_default()));
        skip(&mut k, end, &mut line);
    }
    found
}

/// The first `needle` in `bytes` at or after `from`.
fn find(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    bytes
        .get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|i| from + i)
}

/// Every breach of the rule in `source`, as `line N: message`; empty when
/// the template may be loaded. Comments are skipped; a tag that spans lines
/// is read whole.
pub fn check(source: &str) -> Vec<String> {
    let (Some(safe_anywhere), Some(safe_print), Some(for_loop), Some(forbidden)) = (
        SAFE_ANYWHERE.as_ref(),
        SAFE_PRINT.as_ref(),
        FOR_LOOP.as_ref(),
        FORBIDDEN.as_ref(),
    ) else {
        return vec!["the template lint could not be built".to_string()];
    };
    let mut problems = Vec::new();
    // Loop variables that walk the display tree: `display.…`, or a path
    // under one of them.
    let mut tree = std::collections::HashSet::new();
    for (number, tag) in tags(source) {
        if let Some(capture) = for_loop.captures(tag) {
            let (var, path) = (&capture[1], &capture[2]);
            let root = path.split('.').next().unwrap_or_default();
            if root == "display" || tree.contains(root) {
                tree.insert(var.to_string());
            }
        }
        if safe_anywhere.is_match(tag) {
            let expression = safe_print
                .captures(tag)
                .and_then(|c| c.get(1))
                .map(|m| m.as_str());
            match expression {
                Some(expression) if allowed(expression, &tree) => {}
                Some(expression) => problems.push(format!(
                    "line {number}: `{expression} | safe`: only a field's, group's or row's `html` from the display tree and `plugin_output` may be printed unescaped"
                )),
                None => problems.push(format!(
                    "line {number}: `safe` may only end a tag that prints one path, `{{{{ path | safe }}}}`"
                )),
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
        let source = "{% for region in display.lens.regions %}{% for part in region.items %}{% if part.group %}{{ part.group.html | safe }}{% else %}{{ part.field.html|safe }}{% endif %}{% endfor %}{% endfor %}{{ plugin_output | safe }} {# SAFE: anything | safe here is a comment #}";
        assert!(check(source).is_empty(), "{:?}", check(source));
    }

    #[test]
    fn html_from_anything_but_the_tree_is_refused() {
        assert!(!check("{{ item.field.html | safe }}").is_empty());
        assert!(
            !check("{% for part in item.parts %}{{ part.field.html | safe }}{% endfor %}")
                .is_empty()
        );
    }

    #[test]
    fn a_computed_value_printed_safe_is_refused() {
        assert!(!check("{{ item.title | upper() | safe }}").is_empty());
        assert!(!check("{{ get_html() | safe }}").is_empty());
        assert!(!check("{{ \"<b>\" ~ x | safe }}").is_empty());
    }

    #[test]
    fn a_multibyte_character_in_a_tag_does_not_panic() {
        // A non-breaking space and an accented name, outside any string.
        let source = "{{\u{a0}tìtolo\u{a0}}}\n{% if é %}{{ x | safe }}{% endif %}";
        let problems = check(source);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].starts_with("line 2:"), "{problems:?}");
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
