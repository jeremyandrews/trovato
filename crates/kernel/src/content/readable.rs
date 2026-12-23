//! Code, patches and quotes a keyboard and a screen reader can read, in the
//! block editor's blocks and in formatted text alike.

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
