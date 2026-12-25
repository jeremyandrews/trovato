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

/// Any `for` tag, whatever it binds, and the `endfor` that closes one.
static FOR_ANY: LazyLock<Option<regex::Regex>> =
    LazyLock::new(|| regex::Regex::new(r"^\{%-?\s*(for|endfor)\b").ok());

/// A `set` or `set_global` and the name it binds.
static SET: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
    regex::Regex::new(r"^\{%-?\s*set(?:_global)?\s+([A-Za-z_][A-Za-z0-9_]*)").ok()
});

/// The loops open at a point of a template, innermost last, each with
/// whether its variable walks the display tree, and every name a `set`
/// rebinds. A loop variable vouches for its values only inside its own
/// loop and only while nothing rebinds its name: `row` of a loop over
/// `display.sections` says nothing about a later `row` over `query`.
#[derive(Default)]
struct Loops {
    open: Vec<(String, bool)>,
    rebound: std::collections::HashSet<String>,
}

impl Loops {
    /// Whether `name`, here, is a loop variable that walks the display tree.
    fn contains(&self, name: &str) -> bool {
        !self.rebound.contains(name)
            && self
                .open
                .iter()
                .rev()
                .find(|(var, _)| var == name)
                .is_some_and(|(_, tree)| *tree)
    }
}

/// What a template may not contain at all.
static FORBIDDEN: LazyLock<Option<regex::Regex>> =
    LazyLock::new(|| regex::Regex::new(r"\{%-?\s*(autoescape\s+false|filter\s+safe)\b").ok());

/// Whether `expression`, printed with `safe`, is one the tree vouches for:
/// the sanitised plugin fragment, or the `html` of a field, group or row
/// reached through a loop variable that walks the display tree (`tree`
/// holds those variables).
fn allowed(expression: &str, tree: &Loops) -> bool {
    // The sanitised plugin fragment, and a plugin layout's cleaned drawing
    // of a lens's regions (`super::walls`).
    if expression == "plugin_output" || expression == "display.lens.layout_html" {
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
    spans(source)
        .into_iter()
        .filter(|span| !span.comment)
        .map(|span| {
            (
                span.line,
                source.get(span.start..span.end).unwrap_or_default(),
            )
        })
        .collect()
}

/// One Tera tag or comment of a template: where it starts and ends, and the
/// line it starts on.
struct Span {
    line: usize,
    start: usize,
    end: usize,
    comment: bool,
}

/// Every Tera tag and comment of `source`, read as [`tags`] reads them.
fn spans(source: &str) -> Vec<Span> {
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
                found.push(Span {
                    line,
                    start: k,
                    end: to,
                    comment: true,
                });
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
        found.push(Span {
            line,
            start,
            end,
            comment: false,
        });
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
    check_with(source, Rules::Kernel)
}

/// Which rule set a template is read under.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rules {
    /// A kernel or theme display template.
    Kernel,
    /// A plugin's display template: stricter (see [`check_plugin`]).
    Plugin,
}

/// The names `safe` may end in a plugin template: the plan's drawn row,
/// field and group (`docs/design/display.md`, section 8).
const PLUGIN_SAFE: &[&str] = &["row", "field", "group"];

/// Whether `expression` may be printed with `safe` in a plugin template:
/// `<x>.html` where `<x>` is `row`, `field` or `group`, reached through a
/// loop variable that walks the display tree (`row.html`, `part.field.html`).
fn plugin_allowed(expression: &str, tree: &Loops) -> bool {
    let parts: Vec<&str> = expression.split('.').collect();
    match parts.as_slice() {
        [root, "html"] => PLUGIN_SAFE.contains(root) && tree.contains(*root),
        [root, .., name, "html"] => PLUGIN_SAFE.contains(name) && tree.contains(*root),
        _ => false,
    }
}

/// A tag that pulls in another template, and its literal names.
static PULLS_IN: LazyLock<Option<regex::Regex>> =
    LazyLock::new(|| regex::Regex::new(r"^\{%-?\s*(include|import|extends)\b").ok());

/// A string literal inside a tag.
static STRING_LITERAL: LazyLock<Option<regex::Regex>> =
    LazyLock::new(|| regex::Regex::new(r#""([^"]*)"|'([^']*)'|`([^`]*)`"#).ok());

/// What a plugin template's own markup may not contain: a script element, a
/// style element or attribute, an event handler attribute (`onclick`, also
/// one whose name a tag completes), a `javascript:` address.
static PLUGIN_MARKUP: LazyLock<Option<Vec<(regex::Regex, &'static str)>>> = LazyLock::new(|| {
    let rules = [
        (
            r"(?i)<\s*script\b",
            "an inline `<script>`: a spread ships at most one module, declared in its `.spread.toml`",
        ),
        (
            r"(?i)<\s*style\b",
            "a `<style>` element: stylesheets are declared in the definition",
        ),
        (
            r"(?i)<\s*(base|meta|link|iframe|frame|object|embed|form|template|svg|math)\b",
            "an element a display template may not carry (`base`, `meta`, `link`, `iframe`, `object`, `embed`, `form`, `template`, `svg`, `math`)",
        ),
        (
            // Read with the tags removed, so `on{{ x }}=` arrives as `on=`.
            r#"(?i)(?:^|[\s"'/;}])on(?:[a-z0-9_-]+\s*)?="#,
            "an event handler attribute (`on...=`): behaviour comes from a module, never inline",
        ),
        (
            r#"(?i)(?:^|[\s"'/;}])style\s*="#,
            "a `style` attribute: settings choose tokens and declared classes, never free CSS",
        ),
        (r"(?i)javascript\s*:", "a `javascript:` address"),
    ];
    rules
        .into_iter()
        .map(|(pattern, message)| regex::Regex::new(pattern).ok().map(|r| (r, message)))
        .collect()
});

/// The markup of `source` as the template writes it around its tags: every
/// Tera tag and comment removed (read as [`tags`] reads them, a string
/// inside a tag included) and only its newlines kept, so line numbers still
/// match the file. Removing a tag joins what it split, so `<scr{{ "" }}ipt>`
/// and `on{{ x }}click=` read as the markup a browser would see.
fn markup_text(source: &str) -> String {
    let mut out = String::with_capacity(source.len());
    let mut at = 0;
    for span in spans(source) {
        out.push_str(source.get(at..span.start).unwrap_or_default());
        let removed = source.get(span.start..span.end).unwrap_or_default();
        out.extend(removed.chars().filter(|c| *c == '\n'));
        at = span.end;
    }
    out.push_str(source.get(at..).unwrap_or_default());
    out
}

/// The newlines in `source` between byte `from` and byte `to`.
fn newlines(source: &str, from: usize, to: usize) -> usize {
    source
        .as_bytes()
        .get(from..to)
        .map_or(0, |b| b.iter().filter(|c| **c == b'\n').count())
}

/// Every breach of the plugin rule in `source`, as `line N: message`; empty
/// when the template may be loaded. A plugin's spread, look, lens and lens
/// layout templates are read under it at startup
/// (`docs/design/display.md`, section 8), on top of every kernel rule:
///
/// - `safe` only on `row.html`, `field.html` and `group.html` of the
///   display tree, the plan's drawn markup;
/// - `include`, `import` and `extends` only of a template `own` accepts
///   (one of the plugin's own display templates), named literally;
/// - no inline `<script>`, `<style>`, `style` attribute, `on*` event
///   handler attribute or `javascript:` address in its markup.
pub fn check_plugin(source: &str, own: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut problems = check_with(source, Rules::Plugin);
    let (Some(pulls_in), Some(literal), Some(markup)) = (
        PULLS_IN.as_ref(),
        STRING_LITERAL.as_ref(),
        PLUGIN_MARKUP.as_ref(),
    ) else {
        problems.push("the template lint could not be built".to_string());
        return problems;
    };
    for (number, tag) in tags(source) {
        let Some(capture) = pulls_in.captures(tag) else {
            continue;
        };
        let what = &capture[1];
        let names: Vec<&str> = literal
            .captures_iter(tag)
            .filter_map(|c| c.get(1).or(c.get(2)).or(c.get(3)))
            .map(|m| m.as_str())
            .collect();
        if names.is_empty() {
            problems.push(format!(
                "line {number}: `{what}` names no template literally"
            ));
        }
        for name in names {
            if !own(name) {
                problems.push(format!(
                    "line {number}: `{what} \"{name}\"`: a plugin display template may only {what} its own plugin's display templates"
                ));
            }
        }
    }
    let text = markup_text(source);
    for (pattern, message) in markup {
        // Matches come in order, so each line number counts only the
        // newlines since the last match: one pass over the text per rule.
        let (mut at, mut line) = (0, 1);
        for found in pattern.find_iter(&text) {
            line += newlines(&text, at, found.start());
            at = found.start();
            problems.push(format!("line {line}: {message}"));
        }
    }
    problems
}

/// The template names `source` pulls in literally with `include`, `import`
/// or `extends`, in order.
pub fn pulled_in(source: &str) -> Vec<String> {
    let (Some(pulls_in), Some(literal)) = (PULLS_IN.as_ref(), STRING_LITERAL.as_ref()) else {
        return Vec::new();
    };
    tags(source)
        .into_iter()
        .filter(|(_, tag)| pulls_in.is_match(tag))
        .flat_map(|(_, tag)| {
            literal
                .captures_iter(tag)
                .filter_map(|c| c.get(1).or(c.get(2)).or(c.get(3)))
                .map(|m| m.as_str().to_string())
                .collect::<Vec<_>>()
        })
        .collect()
}

/// [`check`] under `rules`.
fn check_with(source: &str, rules: Rules) -> Vec<String> {
    let (
        Some(safe_anywhere),
        Some(safe_print),
        Some(for_loop),
        Some(for_any),
        Some(set),
        Some(forbidden),
    ) = (
        SAFE_ANYWHERE.as_ref(),
        SAFE_PRINT.as_ref(),
        FOR_LOOP.as_ref(),
        FOR_ANY.as_ref(),
        SET.as_ref(),
        FORBIDDEN.as_ref(),
    ) else {

        return vec!["the template lint could not be built".to_string()];
    };
    let mut problems = Vec::new();
    // Loop variables that walk the display tree: `display.…`, or a path
    // under one of them.
    let mut tree = Loops::default();
    for (number, tag) in tags(source) {
        match for_any.captures(tag).as_ref().map(|c| &c[1]) {
            Some("for") => {
                let binding = for_loop.captures(tag).map(|capture| {
                    let (var, path) = (&capture[1], &capture[2]);
                    let root = path.split('.').next().unwrap_or_default();
                    (var.to_string(), root == "display" || tree.contains(root))
                });
                // A loop that binds two names (`for k, v in ...`) walks
                // nothing the lint vouches for, and still closes with an
                // `endfor`.
                tree.open.push(binding.unwrap_or_default());
            }
            Some(_) => {
                tree.open.pop();
            }
            None => {}
        }
        if let Some(capture) = set.captures(tag) {
            tree.rebound.insert(capture[1].to_string());
        }

        if safe_anywhere.is_match(tag) {
            let expression = safe_print
                .captures(tag)
                .and_then(|c| c.get(1))
                .map(|m| m.as_str());
            match expression {
                Some(expression) if rules == Rules::Kernel && allowed(expression, &tree) => {}
                Some(expression) if rules == Rules::Plugin && plugin_allowed(expression, &tree) => {}
                Some(expression) if rules == Rules::Plugin => problems.push(format!(
                    "line {number}: `{expression} | safe`: a plugin template may print only `row.html`, `field.html` and `group.html` of the display tree unescaped"
                )),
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

    fn own(name: &str) -> bool {
        name.starts_with("spreads/ribbon")
    }

    #[test]
    fn a_plugin_template_may_print_only_row_field_and_group_html() {
        let ok = "{% for section in display.sections %}{% for row in section.rows %}<li>{{ row.html | safe }}</li>{% for field in row.cells %}{{ field.html | safe }}{% endfor %}{% endfor %}{% endfor %}";
        assert!(
            check_plugin(ok, &own).is_empty(),
            "{:?}",
            check_plugin(ok, &own)
        );
        for bad in [
            "{{ plugin_output | safe }}",
            "{% for section in display.sections %}{% for x in section.rows %}{{ x.html | safe }}{% endfor %}{% endfor %}",
            "{{ display.settings.separator | safe }}",
            "{% for row in items %}{{ row.html | safe }}{% endfor %}",
        ] {
            let problems = check_plugin(bad, &own);
            assert!(!problems.is_empty(), "{bad}");
            assert!(problems[0].starts_with("line 1:"), "{problems:?}");
        }
    }

    #[test]
    fn a_loop_variable_vouches_only_inside_its_own_loop() {
        let tree = "{% for section in display.sections %}{% for row in section.rows %}{{ row.html | safe }}{% endfor %}{% endfor %}";
        assert!(check_plugin(tree, &own).is_empty());
        for bad in [
            // The same name, after its loop closed, over something else.
            "{% for row in display.sections %}{% endfor %}{% for row in query.definition.filters %}{{ row.html | safe }}{% endfor %}",
            // After its loop closed at all.
            "{% for row in display.sections %}{% endfor %}{{ row.html | safe }}",
            // Shadowed by an inner loop over something else.
            "{% for row in display.sections %}{% for row in query.filters %}{{ row.html | safe }}{% endfor %}{% endfor %}",
            // Rebound by a `set`.
            "{% for row in display.sections %}{% set row = query %}{{ row.html | safe }}{% endfor %}",
            // A two name loop closes, and the outer loop is still the one
            // that binds `row`.
            "{% for k, row in query.map %}{{ row.html | safe }}{% endfor %}",
        ] {
            let problems = check_plugin(bad, &own);
            assert!(
                problems.iter().any(|p| p.contains("| safe")),
                "{bad}: {problems:?}"
            );
        }
        let nested = "{% for section in display.sections %}{% for k, v in query.map %}{% endfor %}{% for row in section.rows %}{{ row.html | safe }}{% endfor %}{% endfor %}";
        assert!(
            check_plugin(nested, &own).is_empty(),
            "{:?}",
            check_plugin(nested, &own)
        );
    }

    #[test]
    fn every_markup_breach_is_named_with_its_own_line() {
        let source = "<p onclick=\"a\">\n<p onclick=\"b\">\n\n<p onclick=\"c\"><p onclick=\"d\">";
        let lines: Vec<String> = check_plugin(source, &own)
            .into_iter()
            .map(|p| p.split(':').next().unwrap_or_default().to_string())
            .collect();
        assert_eq!(lines, ["line 1", "line 2", "line 4", "line 4"]);
    }

    #[test]
    fn a_plugin_template_may_pull_in_only_its_own_display_templates() {
        assert!(check_plugin("{% include \"spreads/ribbon_item.html\" %}", &own).is_empty());
        for bad in [
            "{% include \"base.html\" %}",
            "{% extends \"spreads/grid.html\" %}",
            "{% import \"macros/forms.html\" as forms %}",
            "{% include [\"spreads/ribbon_a.html\", \"lens/card.html\"] %}",
        ] {
            let problems = check_plugin(bad, &own);
            assert!(
                problems
                    .iter()
                    .any(|p| p.contains("its own plugin's display templates")),
                "{bad}: {problems:?}"
            );
        }
    }

    #[test]
    fn a_plugin_template_may_not_carry_script_style_or_handlers() {
        for (bad, wanted) in [
            (
                "<p>\n<script>alert(1)</script>",
                "line 2: an inline `<script>`",
            ),
            ("<SCRIPT src=\"/x.js\"></SCRIPT>", "inline `<script>`"),
            ("<li onclick=\"go()\">", "event handler"),
            ("<li\n  onmouseover = 'go()'>", "line 2: an event handler"),
            (
                "<li on{{ display.settings.event }}=\"go()\">",
                "event handler",
            ),
            ("<li style=\"color: red\">", "`style` attribute"),
            ("<style>li { color: red }</style>", "`<style>` element"),
            ("<a href=\"javascript:go()\">", "`javascript:`"),
        ] {
            let problems = check_plugin(bad, &own);
            assert!(
                problems.iter().any(|p| p.contains(wanted)),
                "{bad}: {problems:?}"
            );
        }
        // A tag splitting the markup, or a comment marker inside a string,
        // hides nothing: the markup is read with every tag removed.
        for (bad, wanted) in [
            (
                "<scr{{ \"\" }}ipt src=\"/x.js\"></scr{{ \"\" }}ipt>",
                "inline `<script>`",
            ),
            (
                "{{ \"{#\" }}<script src=\"https://cdn.example/x.js\"></script>{{ \"#}\" }}",
                "inline `<script>`",
            ),
            (
                "<li on{% if true %}{% endif %}click=\"go()\">",
                "event handler",
            ),
            ("<li st{{ \"\" }}yle=\"color: red\">", "`style` attribute"),
            (
                "<form action=\"https://elsewhere.example/\">",
                "may not carry",
            ),
            (
                "<base href=\"https://elsewhere.example/\">",
                "may not carry",
            ),
            (
                "<iframe src=\"https://elsewhere.example/\"></iframe>",
                "may not carry",
            ),
        ] {
            let problems = check_plugin(bad, &own);
            assert!(
                problems.iter().any(|p| p.contains(wanted)),
                "{bad}: {problems:?}"
            );
        }
        // Words in text and in comments are not markup.
        assert!(check_plugin("<p>Carry on = keep going</p>", &own).is_empty());
        assert!(check_plugin("{# <script> onclick= #}<p class=\"on\">online</p>", &own).is_empty());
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
