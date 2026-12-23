//! Code, patches and quotes a keyboard and a screen reader can read, in the
//! block editor's blocks and in formatted text alike.

use unicode_width::UnicodeWidthChar;

use super::block_render::is_diff;
use crate::routes::helpers::html_escape;

/// The columns a code block always has room for: what fits at 320 CSS pixels
/// at the largest text size.
const NARROWEST: usize = 20;

/// The deepest quote with a class of its own; a deeper one shares it.
const DEEPEST_QUOTE: usize = 6;

/// `html`, already sanitized, with
/// - each `<pre>` that may scroll a named region a keyboard can focus,
/// - each line of a patch in a `diff-line` span, classed by its marker,
/// - each `<blockquote>` classed by its depth, `quote-depth-1` to `-6`.
///
/// It adds only markup written here and a language name
/// ([`crate::theme::is_language_name`]). It relies on sanitized HTML writing
/// `<` and `>` nowhere but around a tag.
pub(crate) fn readable(html: String) -> String {
    if !html.contains("<pre") && !html.contains("<blockquote") {
        return html;
    }
    let mut out = String::with_capacity(html.len() + 256);
    let mut quotes = 0usize;
    let mut rest = html.as_str();
    while let Some(at) = rest.find('<') {
        out.push_str(&rest[..at]);
        let (tag, after) = split_tag(&rest[at..]);
        rest = after;
        match tag[1..].trim_end_matches('>').split(' ').next() {
            Some("blockquote") => {
                quotes += 1;
                push_quote(&mut out, tag, quotes.min(DEEPEST_QUOTE));
            }
            Some("/blockquote") => {
                quotes = quotes.saturating_sub(1);
                out.push_str(tag);
            }
            Some("pre") => {
                let (body, after) = after.split_at(after.find("</pre>").unwrap_or(after.len()));
                push_code(&mut out, tag, body);
                rest = after;
            }
            _ => out.push_str(tag),
        }
    }
    out.push_str(rest);
    out
}

/// The tag `html` starts with, and what follows it.
fn split_tag(html: &str) -> (&str, &str) {
    html.split_at(html.find('>').map_or(html.len(), |end| end + 1))
}

fn push_quote(out: &mut String, tag: &str, depth: usize) {
    let class = format!("quote-depth-{depth}");
    match tag.split_once(" class=\"") {
        Some((before, own)) => {
            out.extend([before, " class=\"", &class, " ", own]);
        }
        None => {
            let own = &tag["<blockquote".len()..];
            out.extend(["<blockquote class=\"", &class, "\"", own]);
        }
    }
}

fn push_code(out: &mut String, tag: &str, body: &str) {
    let (code_tag, code) = if body.starts_with("<code") {
        split_tag(body)
    } else {
        ("", body)
    };
    let language = language_of(code_tag).or_else(|| language_of(tag));
    let patch = language.is_some_and(is_diff);
    out.push_str("<pre");
    if columns(body) > NARROWEST {
        let name = match language {
            _ if patch => crate::i18n::text("Patch", &[]),
            Some(language) => crate::i18n::text("Code: {language}", &[("language", language)]),
            None => crate::i18n::text("Code", &[]),
        };
        out.push_str(" tabindex=\"0\" role=\"region\" aria-label=\"");
        out.push_str(&html_escape(&name));
        out.push('"');
    }
    out.push_str(&tag["<pre".len()..]);
    out.push_str(code_tag);
    let (code, end) = code.split_at(code.rfind("</code>").unwrap_or(code.len()));
    if patch && code.lines().all(is_balanced) {
        push_patch(out, code);
    } else {
        out.push_str(code);
    }
    out.push_str(end);
}

/// The language `tag`'s class names, when it is a name.
fn language_of(tag: &str) -> Option<&str> {
    let classes = tag.split_once(" class=\"")?.1.split('"').next()?;
    classes
        .split_whitespace()
        .find_map(|class| class.strip_prefix("language-"))
        .filter(|name| crate::theme::is_language_name(name))
}

/// The columns of the longest line of `code` (escaped, perhaps with tags),
/// tabs running to the next multiple of 8.
fn columns(code: &str) -> usize {
    let (mut longest, mut column) = (0, 0);
    let mut rest = code;
    while let Some(c) = rest.chars().next() {
        let mut taken = c.len_utf8();
        match c {
            '<' => {
                let (tag, _) = split_tag(rest);
                taken = tag.len();
                if tag.starts_with("<br") {
                    column = 0;
                }
            }
            '&' => {
                taken = rest.find(';').map_or(taken, |end| end + 1);
                column += 1;
            }
            '\n' => column = 0,
            '\t' => column = (column / 8 + 1) * 8,
            c => column += c.width().unwrap_or(0),
        }
        longest = longest.max(column);
        rest = &rest[taken..];
    }
    longest
}

/// Whether every tag `line` opens it also closes, so a span can hold it.
fn is_balanced(line: &str) -> bool {
    let mut open = 0usize;
    for (at, _) in line.match_indices('<') {
        if !line[at..].starts_with("</") {
            open += 1;
        } else if open == 0 {
            return false;
        } else {
            open -= 1;
        }
    }
    open == 0
}

/// Each line of `code` in a span, its line break outside it so the text
/// reads and copies as before.
fn push_patch(out: &mut String, code: &str) {
    let mut lines = code.split_inclusive('\n').peekable();
    // What `git format-patch` writes before the first hunk is a message,
    // whose own lines may start with a dash.
    let mut in_hunk = !code.lines().any(|line| shown(line).starts_with("@@"));
    let mut old_file = false;
    while let Some(line) = lines.next() {
        let text = line.trim_end_matches(['\r', '\n']);
        let marks = |line: &str, marker| shown(line).starts_with(marker);
        // The file header's `---` and `+++` are a pair of lines.
        let new_file = old_file && marks(text, "+++ ");
        old_file = marks(text, "--- ") && lines.peek().is_some_and(|next| marks(next, "+++ "));
        in_hunk |= marks(text, "@@");
        // `-- ` alone starts the mail's signature.
        out.push_str(
            if !in_hunk || old_file || new_file || shown(text) == "-- " {
                "<span class=\"diff-line\">"
            } else if marks(text, "@@") {
                "<span class=\"diff-line diff-line--hunk\">"
            } else if marks(text, "+") {
                "<span class=\"diff-line diff-line--added\">"
            } else if marks(text, "-") {
                "<span class=\"diff-line diff-line--removed\">"
            } else {
                "<span class=\"diff-line\">"
            },
        );
        out.extend([text, "</span>", &line[text.len()..]]);
    }
}

/// `line` from its first character of text, past any tags before it.
fn shown(mut line: &str) -> &str {
    while line.starts_with('<') {
        line = split_tag(line).1;
    }
    line
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    const REGION: &str = r#"<pre tabindex="0" role="region" aria-label="#;

    fn block(code: &str, language: &str) -> String {
        crate::content::render_blocks(&[serde_json::json!({
            "type": "code", "data": { "code": code, "language": language },
        })])
    }

    fn formatted(html: &str) -> String {
        crate::content::FilterPipeline::filtered_html().process(html)
    }

    /// `code` through both paths, as one language's code block.
    fn both(code: &str, language: &str) -> [String; 2] {
        let escaped = tera::escape_html(code).replace("&#x2F;", "/");
        [
            block(code, language),
            formatted(&format!(
                r#"<pre><code class="language-{language}">{escaped}</code></pre>"#
            )),
        ]
    }

    #[test]
    fn a_block_with_a_line_over_20_columns_takes_keyboard_focus() {
        for (code, scrolls) in [
            ("12345678901234567890".to_string(), false),
            ("123456789012345678901".to_string(), true),
            ("short\n123456789012345678901\nshort\n".to_string(), true),
            ("\t\t12345".to_string(), true),
            ("\t\t1234".to_string(), false),
            // A tab runs to the next multiple of 8, wherever it starts.
            ("1234567\t\t12345".to_string(), true),
            ("1234567\t\t1234".to_string(), false),
            // An escaped character is one column, a wide one two.
            ("<".repeat(20), false),
            ("\u{6f22}".repeat(11), true),
        ] {
            for html in both(&code, "") {
                assert_eq!(html.starts_with(REGION), scrolls, "{code:?}: {html}");
            }
        }
    }

    #[test]
    fn a_region_is_named_by_its_language_and_never_by_what_is_not_one() {
        let line = "a line longer than twenty columns";
        for (language, name) in [("rust", "Code: rust"), ("diff", "Patch"), ("", "Code")] {
            for html in both(line, language) {
                assert!(html.starts_with(&format!("{REGION}\"{name}\">")), "{html}");
            }
        }
        let html = formatted(&format!(
            r#"<pre><code class="language-x&quot;onfocus=&quot;y">{line}</code></pre>"#
        ));
        assert!(html.starts_with(&format!("{REGION}\"Code\">")), "{html}");
    }

    /// Every line keeps its text, its marker first; the file header's `---`
    /// and `+++` are neither removed nor added lines.
    #[test]
    fn patch_lines_are_classed_and_keep_their_markers_and_escaping() {
        let patch = "--- a/x\r\n+++ b/x\n@@ -1 +1 @@\n a\n-<img src=x onerror=y>\n+b\n\n--- gone";
        let lines = "<span class=\"diff-line\">--- a/x</span>\r\n\
             <span class=\"diff-line\">+++ b/x</span>\n\
             <span class=\"diff-line diff-line--hunk\">@@ -1 +1 @@</span>\n\
             <span class=\"diff-line\"> a</span>\n\
             <span class=\"diff-line diff-line--removed\">-&lt;img src=x onerror=y&gt;</span>\n\
             <span class=\"diff-line diff-line--added\">+b</span>\n\
             <span class=\"diff-line\"></span>\n\
             <span class=\"diff-line diff-line--removed\">--- gone</span>";
        let [block, formatted] = both(patch, "diff");
        assert!(block.contains(lines), "{block}");
        // The HTML parser reads a carriage return and line feed as one break.
        assert!(formatted.contains(&lines.replace('\r', "")), "{formatted}");
        assert!(!both("+a", "c").concat().contains("diff-line"));
    }

    #[test]
    fn a_mailed_patch_classes_its_hunks_and_not_its_message_or_signature() {
        let mail = "- a point\n---\n x | 2 +-\n@@ -1 +1 @@\n-a\n+b\n-- \n2.39";
        for html in both(mail, "diff") {
            let classed: Vec<&str> = html
                .split("diff-line--")
                .skip(1)
                .map(|line| line.split('<').next().unwrap())
                .collect();
            assert_eq!(
                classed,
                ["hunk\">@@ -1 +1 @@", "removed\">-a", "added\">+b"],
                "{html}"
            );
        }
    }

    /// The pass finds tags by `<` and `>`, so an attribute must never hold
    /// either bare.
    #[test]
    fn a_tag_written_in_an_attribute_is_not_marked_up() {
        let html = formatted(
            r#"<a title="<pre onfocus=x>12345678901234567890">a</a><blockquote>q</blockquote>"#,
        );
        assert!(!html.contains("tabindex"), "{html}");
        assert!(html.contains(r#"title="&lt;pre onfocus=x&gt;"#), "{html}");
    }

    /// Markup across a line break cannot be cut into lines, so the patch
    /// stays as its author wrote it.
    #[test]
    fn a_patch_with_markup_across_lines_is_left_whole() {
        let html = formatted(
            r#"<pre><code class="language-diff"><b>+a</b>
<b>-b
</b></code></pre>"#,
        );
        assert!(!html.contains("diff-line"), "{html}");
    }

    #[test]
    fn each_quote_says_how_deep_it_is() {
        let html = formatted(
            "<blockquote>a<blockquote>b<blockquote>c</blockquote></blockquote></blockquote>\
             <blockquote>d</blockquote>",
        );
        assert_eq!(
            html,
            "<blockquote class=\"quote-depth-1\">a<blockquote class=\"quote-depth-2\">b\
             <blockquote class=\"quote-depth-3\">c</blockquote></blockquote></blockquote>\
             <blockquote class=\"quote-depth-1\">d</blockquote>"
        );
        let quote = serde_json::json!({ "type": "quote", "data": { "text": "a" } });
        assert_eq!(
            crate::content::render_blocks(&[quote]),
            "<blockquote class=\"quote-depth-1\"><p>a</p></blockquote>"
        );
    }

    #[test]
    fn a_quote_keeps_its_own_class_and_the_depth_stops_at_six() {
        let html = crate::content::FilterPipeline::full_html().process(&format!(
            "<blockquote class=\"mail\">{}x",
            "<blockquote>".repeat(8)
        ));
        assert!(
            html.starts_with("<blockquote class=\"quote-depth-1 mail\">"),
            "{html}"
        );
        assert_eq!(html.matches("quote-depth-6").count(), 4, "{html}");
    }
}
