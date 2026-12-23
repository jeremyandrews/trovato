//! Server-side block rendering for Editor.js content (Epic 24.5, 24.6, 24.7).
//!
//! Converts Editor.js block JSON into semantic HTML:
//! - Paragraph, heading, image, list, quote, code, delimiter, embed
//! - Code blocks use `syntect` for syntax highlighting (24.6), as classed
//!   tokens (`code_block`)
//! - Embed blocks enforce a URL whitelist for iframe rendering (24.7)

use serde_json::Value;
use std::sync::LazyLock;

use crate::routes::helpers::html_escape;

/// Sanitize user-provided rich text, allowing only safe inline HTML.
///
/// The kernel's [`Policy::Basic`](crate::content::Policy::Basic): dangerous
/// tags and attributes stripped, ordinary formatting (`<b>`, `<i>`, `<a>`,
/// `<br>` and the rest) kept.
fn sanitize_text(input: &str) -> String {
    crate::content::FilterPipeline::sanitize(crate::content::Policy::Basic, input)
}

/// Validate that a URL uses a safe scheme (http or https).
fn is_safe_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.starts_with("https://") || trimmed.starts_with("http://")
}

// Pre-loaded syntect resources (Finding 13: avoid reloading per call).
static SYNTAX_SET: LazyLock<syntect::parsing::SyntaxSet> =
    LazyLock::new(syntect::parsing::SyntaxSet::load_defaults_newlines);

/// What every highlighted token's classes start with: `tok-` and one atom of
/// its syntect scope each. `static/css/base.css` maps them to the palette's
/// code token colours (`docs/design/themes.md`, "Code token colours").
pub(crate) const TOKEN_CLASS_PREFIX: &str = "tok-";

/// Render an array of Editor.js blocks into a single HTML string.
///
/// Each block is expected to be a JSON object with at minimum a `"type"` field
/// and a `"data"` object. Unknown block types are silently skipped.
pub fn render_blocks(blocks: &[Value]) -> String {
    let mut html = String::new();
    for block in blocks {
        let block_type = block.get("type").and_then(|t| t.as_str()).unwrap_or("");
        let data = block
            .get("data")
            .cloned()
            .unwrap_or(Value::Object(Default::default()));
        let rendered = match block_type {
            "paragraph" => render_paragraph(&data),
            "heading" | "header" => render_heading(&data),
            "image" => render_image(&data),
            "list" => render_list(&data),
            "quote" => render_quote(&data),
            "code" => render_code(&data),
            "delimiter" => render_delimiter(),
            "embed" => render_embed(&data),
            _ => String::new(),
        };
        html.push_str(&rendered);
    }
    super::readable::readable(html)
}

// ---------------------------------------------------------------------------
// Individual block renderers
// ---------------------------------------------------------------------------

/// Render a paragraph block.
/// Data: `{ "text": "..." }`
fn render_paragraph(data: &Value) -> String {
    let text = data.get("text").and_then(|v| v.as_str()).unwrap_or("");
    format!("<p>{}</p>", sanitize_text(text))
}

/// Render a heading block.
/// Data: `{ "text": "...", "level": 2 }`
fn render_heading(data: &Value) -> String {
    let text = data.get("text").and_then(|v| v.as_str()).unwrap_or("");
    let level = data
        .get("level")
        .and_then(|v| v.as_u64())
        .unwrap_or(2)
        .clamp(1, 6);
    let clean = sanitize_text(text);
    format!("<h{level}>{clean}</h{level}>")
}

/// Render an image block with a figure/figcaption wrapper.
///
/// Data: `{ "file": { "url": "..." }, "alt": "...", "caption": "..." }`
/// or legacy `{ "url": "...", "caption": "..." }`
///
/// The `alt` field is used for the `alt` attribute (required — empty string
/// is valid for decorative images per WCAG). Falls back to caption, then
/// empty string for backward compatibility with blocks created before alt
/// was required.
fn render_image(data: &Value) -> String {
    let url = data
        .get("file")
        .and_then(|f| f.get("url"))
        .and_then(|v| v.as_str())
        .or_else(|| data.get("url").and_then(|v| v.as_str()))
        .unwrap_or("");
    let alt = data
        .get("alt")
        .and_then(|v| v.as_str())
        .or_else(|| data.get("caption").and_then(|v| v.as_str()))
        .unwrap_or("");
    let caption = data.get("caption").and_then(|v| v.as_str()).unwrap_or("");
    let escaped_url = html_escape(url);
    let escaped_alt = html_escape(alt);
    let escaped_caption = html_escape(caption);
    if caption.is_empty() {
        format!(
            "<figure><img src=\"{escaped_url}\" alt=\"{escaped_alt}\" loading=\"lazy\"></figure>"
        )
    } else {
        format!(
            "<figure><img src=\"{escaped_url}\" alt=\"{escaped_alt}\" loading=\"lazy\">\
             <figcaption>{escaped_caption}</figcaption></figure>"
        )
    }
}

/// Render a list block (ordered or unordered).
/// Data: `{ "style": "ordered"|"unordered", "items": ["...", ...] }`
fn render_list(data: &Value) -> String {
    let style = data
        .get("style")
        .and_then(|v| v.as_str())
        .unwrap_or("unordered");
    let tag = if style == "ordered" { "ol" } else { "ul" };

    let items = data.get("items").and_then(|v| v.as_array());
    let mut html = format!("<{tag}>");
    if let Some(items) = items {
        for item in items {
            // Items can be plain strings or objects with a "content" field
            let content = item
                .as_str()
                .or_else(|| item.get("content").and_then(|v| v.as_str()))
                .unwrap_or("");
            html.push_str(&format!("<li>{}</li>", sanitize_text(content)));
        }
    }
    html.push_str(&format!("</{tag}>"));
    html
}

/// Render a quote block.
/// Data: `{ "text": "...", "caption": "..." }`
fn render_quote(data: &Value) -> String {
    let text = data.get("text").and_then(|v| v.as_str()).unwrap_or("");
    let caption = data.get("caption").and_then(|v| v.as_str()).unwrap_or("");
    let clean_text = sanitize_text(text);
    let clean_caption = sanitize_text(caption);
    if clean_caption.is_empty() {
        format!("<blockquote><p>{clean_text}</p></blockquote>")
    } else {
        format!("<blockquote><p>{clean_text}</p><cite>{clean_caption}</cite></blockquote>")
    }
}

/// Render a code block (Epic 24.6) through [`code_block`].
/// Data: `{ "code": "...", "language": "rust" }`
fn render_code(data: &Value) -> String {
    let code = data.get("code").and_then(|v| v.as_str()).unwrap_or("");
    let language = data.get("language").and_then(|v| v.as_str()).unwrap_or("");
    code_block(code, language)
}

/// A code block as the kernel draws one, for the block editor's code block
/// and Markdown's fenced code alike: `<pre><code>`, highlighted as `tok-`
/// classed spans when syntect knows the language, but for a patch: its lines
/// are escaped text, which [`readable`](super::readable::readable) classes at
/// the end of a text format or of [`render_blocks`]. The block is named by a
/// `language-<name>` class only when syntect knows `language`, lowercased,
/// and it is a name ([`crate::theme::is_language_name`]), so the class is
/// one of syntect's own names, never an arbitrary string a writer typed.
/// Otherwise the code is escaped plain text. Never an inline style: the
/// colours are the palette's.
pub(crate) fn code_block(code: &str, language: &str) -> String {
    draw_code_block(code, language, true)
}

/// [`code_block`] without the highlighting: the same `<pre><code>` and
/// language class around escaped plain text, for code past a highlighting
/// budget.
pub(crate) fn plain_code_block(code: &str, language: &str) -> String {
    draw_code_block(code, language, false)
}

/// Whether syntect knows the language `name` names, by file extension or
/// name, ignoring case.
pub(crate) fn is_known_language(name: &str) -> bool {
    syntax_for(name).is_some()
}

/// Whether `language` names a patch, whose lines
/// [`readable`](super::readable::readable) classes instead of syntect.
pub(super) fn is_diff(language: &str) -> bool {
    matches!(language, "diff" | "patch")
}

fn draw_code_block(code: &str, language: &str, highlighted: bool) -> String {
    let name = language.trim().to_ascii_lowercase();
    let syntax = syntax_for(&name);
    let class = match syntax {
        Some(_) if crate::theme::is_language_name(&name) => {
            format!(" class=\"language-{name}\"")
        }
        _ => String::new(),
    };
    let body = syntax
        .filter(|_| highlighted && !is_diff(&name))
        .and_then(|syntax| highlight(code, syntax))
        .unwrap_or_else(|| html_escape(code));
    format!("<pre><code{class}>{body}</code></pre>")
}

/// The syntax syntect has for `language`, by token (a file extension or the
/// lowercased name) and then by exact name.
fn syntax_for(language: &str) -> Option<&'static syntect::parsing::SyntaxReference> {
    if language.is_empty() {
        return None;
    }
    let syntaxes = &*SYNTAX_SET;
    syntaxes
        .find_syntax_by_token(language)
        .or_else(|| syntaxes.find_syntax_by_name(language))
}

/// `code` as classed token spans, or `None` when syntect cannot parse it.
fn highlight(code: &str, syntax: &syntect::parsing::SyntaxReference) -> Option<String> {
    use syntect::html::{ClassStyle, ClassedHTMLGenerator};

    let mut html = ClassedHTMLGenerator::new_with_class_style(
        syntax,
        &SYNTAX_SET,
        ClassStyle::SpacedPrefixed {
            prefix: TOKEN_CLASS_PREFIX,
        },
    );
    for line in syntect::util::LinesWithEndings::from(code) {
        html.parse_html_for_line_which_includes_newline(line).ok()?;
    }
    Some(html.finalize())
}

/// Render a delimiter block as a horizontal rule.
fn render_delimiter() -> String {
    "<hr>".to_string()
}

/// Render an embed block (Epic 24.7).
///
/// Whitelisted sources (YouTube, Vimeo) are rendered as responsive iframes.
/// All other URLs are rendered as safe anchor links.
/// Data: `{ "service": "...", "source": "...", "embed": "...", "caption": "..." }`
fn render_embed(data: &Value) -> String {
    let embed_url = data
        .get("embed")
        .and_then(|v| v.as_str())
        .or_else(|| data.get("source").and_then(|v| v.as_str()))
        .unwrap_or("");

    if embed_url.is_empty() {
        return String::new();
    }

    let caption = data.get("caption").and_then(|v| v.as_str()).unwrap_or("");

    if is_whitelisted_embed(embed_url) {
        let escaped_url = html_escape(embed_url);
        let mut html = format!(
            "<div class=\"embed-responsive\">\
             <iframe src=\"{escaped_url}\" frameborder=\"0\" allowfullscreen></iframe>\
             </div>"
        );
        if !caption.is_empty() {
            html.push_str(&format!(
                "<p class=\"embed-caption\">{}</p>",
                html_escape(caption)
            ));
        }
        html
    } else if is_safe_url(embed_url) {
        let escaped_url = html_escape(embed_url);
        format!("<a href=\"{escaped_url}\">{escaped_url}</a>")
    } else {
        // Reject non-http(s) URLs (e.g., javascript:) — render as plain text only
        let escaped_url = html_escape(embed_url);
        format!("<span>{escaped_url}</span>")
    }
}

// ---------------------------------------------------------------------------
// Embed whitelist (24.7)
// ---------------------------------------------------------------------------

/// Whitelisted embed URL patterns.
const EMBED_WHITELIST: &[&str] = &[
    "youtube.com/watch",
    "youtube.com/embed/",
    "youtu.be/",
    "vimeo.com/",
    "player.vimeo.com/",
];

/// Check whether the given URL matches one of the whitelisted embed patterns.
fn is_whitelisted_embed(url: &str) -> bool {
    // Normalise: strip protocol prefix for matching
    let normalised = url
        .trim_start_matches("https://")
        .trim_start_matches("http://")
        .trim_start_matches("www.");

    EMBED_WHITELIST
        .iter()
        .any(|pattern| normalised.starts_with(pattern))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn render_paragraph_block() {
        let blocks = vec![json!({
            "type": "paragraph",
            "data": { "text": "Hello, world!" }
        })];
        let html = render_blocks(&blocks);
        assert_eq!(html, "<p>Hello, world!</p>");
    }

    #[test]
    fn render_paragraph_with_inline_html() {
        let blocks = vec![json!({
            "type": "paragraph",
            "data": { "text": "This is <b>bold</b> and <i>italic</i>." }
        })];
        let html = render_blocks(&blocks);
        // ammonia preserves safe inline tags like <b> and <i>
        assert_eq!(html, "<p>This is <b>bold</b> and <i>italic</i>.</p>");
    }

    #[test]
    fn render_paragraph_strips_script_tags() {
        let blocks = vec![json!({
            "type": "paragraph",
            "data": { "text": "Hello <script>alert('xss')</script> world" }
        })];
        let html = render_blocks(&blocks);
        assert!(!html.contains("<script>"), "script tags must be stripped");
        assert!(html.contains("Hello"));
        assert!(html.contains("world"));
    }

    #[test]
    fn render_heading_block_level_3() {
        let blocks = vec![json!({
            "type": "heading",
            "data": { "text": "Section Title", "level": 3 }
        })];
        let html = render_blocks(&blocks);
        assert_eq!(html, "<h3>Section Title</h3>");
    }

    #[test]
    fn render_heading_block_default_level() {
        let blocks = vec![json!({
            "type": "heading",
            "data": { "text": "Default" }
        })];
        let html = render_blocks(&blocks);
        assert_eq!(html, "<h2>Default</h2>");
    }

    #[test]
    fn render_heading_clamps_out_of_range_level() {
        let blocks = vec![json!({
            "type": "heading",
            "data": { "text": "Too high", "level": 9 }
        })];
        let html = render_blocks(&blocks);
        assert_eq!(html, "<h6>Too high</h6>");
    }

    #[test]
    fn render_image_block_with_alt() {
        let blocks = vec![json!({
            "type": "image",
            "data": {
                "file": { "url": "https://example.com/photo.jpg" },
                "alt": "Conference venue exterior",
                "caption": "A nice photo"
            }
        })];
        let html = render_blocks(&blocks);
        assert!(html.contains("<figure>"));
        assert!(html.contains("<img src=\"https://example.com/photo.jpg\""));
        assert!(
            html.contains("alt=\"Conference venue exterior\""),
            "alt should use the alt field, not caption: {html}"
        );
        assert!(html.contains("<figcaption>A nice photo</figcaption>"));
        assert!(html.contains("</figure>"));
    }

    #[test]
    fn render_image_block_empty_alt_no_caption() {
        // Decorative image: alt="" and no caption — no figcaption rendered
        let blocks = vec![json!({
            "type": "image",
            "data": {
                "file": { "url": "https://example.com/decorative.jpg" },
                "alt": ""
            }
        })];
        let html = render_blocks(&blocks);
        assert!(
            html.contains("alt=\"\""),
            "Decorative image should have empty alt: {html}"
        );
        assert!(
            !html.contains("<figcaption>"),
            "No figcaption without caption: {html}"
        );
    }

    #[test]
    fn render_image_block_falls_back_to_caption_for_alt() {
        // Legacy image without explicit alt field — falls back to caption
        let blocks = vec![json!({
            "type": "image",
            "data": {
                "file": { "url": "https://example.com/photo.jpg" },
                "caption": "A nice photo"
            }
        })];
        let html = render_blocks(&blocks);
        assert!(
            html.contains("alt=\"A nice photo\""),
            "Should fall back to caption for alt: {html}"
        );
    }

    #[test]
    fn render_image_block_with_direct_url() {
        let blocks = vec![json!({
            "type": "image",
            "data": {
                "url": "https://example.com/direct.png",
                "alt": "Direct URL image",
                "caption": "Direct URL"
            }
        })];
        let html = render_blocks(&blocks);
        assert!(html.contains("src=\"https://example.com/direct.png\""));
        assert!(html.contains("alt=\"Direct URL image\""));
    }

    #[test]
    fn render_list_ordered() {
        let blocks = vec![json!({
            "type": "list",
            "data": {
                "style": "ordered",
                "items": ["First", "Second", "Third"]
            }
        })];
        let html = render_blocks(&blocks);
        assert!(html.starts_with("<ol>"));
        assert!(html.ends_with("</ol>"));
        assert!(html.contains("<li>First</li>"));
        assert!(html.contains("<li>Second</li>"));
        assert!(html.contains("<li>Third</li>"));
    }

    #[test]
    fn render_list_unordered() {
        let blocks = vec![json!({
            "type": "list",
            "data": {
                "style": "unordered",
                "items": ["Apple", "Banana"]
            }
        })];
        let html = render_blocks(&blocks);
        assert!(html.starts_with("<ul>"));
        assert!(html.ends_with("</ul>"));
        assert!(html.contains("<li>Apple</li>"));
    }

    #[test]
    fn render_list_default_unordered() {
        let blocks = vec![json!({
            "type": "list",
            "data": {
                "items": ["Item"]
            }
        })];
        let html = render_blocks(&blocks);
        assert!(html.starts_with("<ul>"));
    }

    #[test]
    fn render_quote_block() {
        let blocks = vec![json!({
            "type": "quote",
            "data": {
                "text": "To be or not to be.",
                "caption": "Shakespeare"
            }
        })];
        let html = render_blocks(&blocks);
        assert!(html.contains("<blockquote class=\"quote-depth-1\">"));
        assert!(html.contains("<p>To be or not to be.</p>"));
        assert!(html.contains("<cite>Shakespeare</cite>"));
        assert!(html.contains("</blockquote>"));
    }

    #[test]
    fn render_quote_without_caption() {
        let blocks = vec![json!({
            "type": "quote",
            "data": { "text": "Just a quote." }
        })];
        let html = render_blocks(&blocks);
        assert_eq!(
            html,
            "<blockquote class=\"quote-depth-1\"><p>Just a quote.</p></blockquote>"
        );
    }

    #[test]
    fn render_code_block_with_rust_highlighting() {
        let blocks = vec![json!({
            "type": "code",
            "data": {
                "code": "fn main() {\n    println!(\"hello\");\n}",
                "language": "rust"
            }
        })];
        let html = render_blocks(&blocks);
        assert!(
            html.starts_with(
                "<pre tabindex=\"0\" role=\"region\" aria-label=\"Code: rust\">\
                 <code class=\"language-rust\">"
            ),
            "Expected language class in output, got: {html}"
        );
        // syntect produces <span> tags for highlighted tokens
        assert!(
            html.contains("<span"),
            "Expected highlighted spans in output, got: {html}"
        );
    }

    #[test]
    fn render_code_block_unknown_language_fallback() {
        let blocks = vec![json!({
            "type": "code",
            "data": {
                "code": "some code here",
                "language": "nonexistent_language_xyz"
            }
        })];
        let html = render_blocks(&blocks);
        assert!(
            html.contains("<pre><code>some code here</code></pre>"),
            "Expected plain fallback, got: {html}"
        );
    }

    /// A language that is not a name never reaches the class attribute: the
    /// block editor's output is not sanitized after this.
    #[test]
    fn a_language_that_is_not_a_name_names_no_class() {
        for language in [r#"x" onmouseover="a"#, "RUST\"><script>", "a b"] {
            let html = render_blocks(&[json!({
                "type": "code",
                "data": { "code": "x", "language": language }
            })]);
            assert_eq!(html, "<pre><code>x</code></pre>", "{language}");
        }
    }

    /// The language class is one of syntect's names, never a string a
    /// writer typed: a well formed name syntect does not know names no
    /// class, and a known one is named in lower case.
    #[test]
    fn only_a_language_syntect_knows_names_a_class() {
        for (language, expected) in [
            ("nosuchlang", "<pre><code>a &lt; b</code></pre>"),
            ("my-own-class", "<pre><code>a &lt; b</code></pre>"),
            ("toml", "<pre><code>a &lt; b</code></pre>"),
        ] {
            assert_eq!(code_block("a < b", language), expected, "{language}");
            assert_eq!(plain_code_block("a < b", language), expected, "{language}");
        }
        for language in ["Rust", "rs", " rust "] {
            let html = code_block("fn f() {}", language);
            assert!(
                html.starts_with(r#"<pre><code class="language-"#) && html.contains("tok-"),
                "{language}: {html}"
            );
        }
        // A patch is named and left to `readable`, whatever the case it is typed in.
        assert_eq!(
            code_block("+a", "Diff"),
            r#"<pre><code class="language-diff">+a</code></pre>"#
        );
        assert_eq!(
            plain_code_block("fn f() {}", "Rust"),
            r#"<pre><code class="language-rust">fn f() {}</code></pre>"#
        );
    }

    #[test]
    fn render_code_block_no_language() {
        let blocks = vec![json!({
            "type": "code",
            "data": { "code": "plain text code" }
        })];
        let html = render_blocks(&blocks);
        assert!(
            html.contains("<pre><code>plain text code</code></pre>"),
            "Expected plain code block, got: {html}"
        );
    }

    #[test]
    fn render_code_escapes_html_in_plain_fallback() {
        let blocks = vec![json!({
            "type": "code",
            "data": { "code": "<script>alert('xss')</script>" }
        })];
        let html = render_blocks(&blocks);
        assert!(!html.contains("<script>"), "HTML should be escaped");
        assert!(html.contains("&lt;script&gt;"));
    }

    #[test]
    fn render_delimiter_block() {
        let blocks = vec![json!({
            "type": "delimiter",
            "data": {}
        })];
        let html = render_blocks(&blocks);
        assert_eq!(html, "<hr>");
    }

    #[test]
    fn render_embed_youtube_watch() {
        let blocks = vec![json!({
            "type": "embed",
            "data": {
                "embed": "https://www.youtube.com/watch?v=dQw4w9WgXcQ",
                "caption": "A video"
            }
        })];
        let html = render_blocks(&blocks);
        assert!(
            html.contains("<iframe"),
            "YouTube embeds should produce an iframe, got: {html}"
        );
        assert!(html.contains("youtube.com/watch"));
        assert!(html.contains("allowfullscreen"));
    }

    #[test]
    fn render_embed_youtube_short_url() {
        let blocks = vec![json!({
            "type": "embed",
            "data": {
                "embed": "https://youtu.be/dQw4w9WgXcQ"
            }
        })];
        let html = render_blocks(&blocks);
        assert!(
            html.contains("<iframe"),
            "Short YouTube URL should produce iframe"
        );
    }

    #[test]
    fn render_embed_vimeo() {
        let blocks = vec![json!({
            "type": "embed",
            "data": {
                "embed": "https://vimeo.com/123456789"
            }
        })];
        let html = render_blocks(&blocks);
        assert!(
            html.contains("<iframe"),
            "Vimeo embeds should produce an iframe"
        );
        assert!(html.contains("vimeo.com/123456789"));
    }

    #[test]
    fn render_embed_non_whitelisted_url() {
        let blocks = vec![json!({
            "type": "embed",
            "data": {
                "embed": "https://evil.example.com/payload"
            }
        })];
        let html = render_blocks(&blocks);
        assert!(
            !html.contains("<iframe"),
            "Non-whitelisted URLs must not produce an iframe, got: {html}"
        );
        assert!(
            html.contains("<a href="),
            "Non-whitelisted URLs should produce a safe link, got: {html}"
        );
        assert!(html.contains("evil.example.com/payload"));
    }

    #[test]
    fn render_embed_empty_url() {
        let blocks = vec![json!({
            "type": "embed",
            "data": {}
        })];
        let html = render_blocks(&blocks);
        assert!(html.is_empty());
    }

    #[test]
    fn render_multiple_blocks() {
        let blocks = vec![
            json!({ "type": "heading", "data": { "text": "Title", "level": 1 } }),
            json!({ "type": "paragraph", "data": { "text": "Body text." } }),
            json!({ "type": "delimiter", "data": {} }),
        ];
        let html = render_blocks(&blocks);
        assert_eq!(html, "<h1>Title</h1><p>Body text.</p><hr>");
    }

    #[test]
    fn render_unknown_block_type_skipped() {
        let blocks = vec![json!({
            "type": "unknown_widget",
            "data": { "foo": "bar" }
        })];
        let html = render_blocks(&blocks);
        assert!(html.is_empty(), "Unknown types should be silently skipped");
    }

    #[test]
    fn image_escapes_url_and_caption() {
        let blocks = vec![json!({
            "type": "image",
            "data": {
                "url": "https://example.com/photo.jpg?a=1&b=2",
                "caption": "A <b>bold</b> caption"
            }
        })];
        let html = render_blocks(&blocks);
        assert!(
            html.contains("&amp;b=2"),
            "URL ampersands should be escaped"
        );
        assert!(
            html.contains("&lt;b&gt;bold&lt;/b&gt;"),
            "Caption HTML should be escaped"
        );
    }

    #[test]
    fn embed_whitelist_rejects_similar_domains() {
        // Domains that look similar but are not in the whitelist
        assert!(!is_whitelisted_embed("https://notyoutube.com/watch?v=abc"));
        assert!(!is_whitelisted_embed(
            "https://youtube.com.evil.com/watch?v=abc"
        ));
        assert!(!is_whitelisted_embed("https://fakevimeo.com/12345"));
    }

    #[test]
    fn embed_whitelist_accepts_known_sources() {
        assert!(is_whitelisted_embed("https://youtube.com/watch?v=abc123"));
        assert!(is_whitelisted_embed(
            "https://www.youtube.com/watch?v=abc123"
        ));
        assert!(is_whitelisted_embed("https://youtu.be/abc123"));
        assert!(is_whitelisted_embed("https://vimeo.com/123456"));
        assert!(is_whitelisted_embed("https://www.vimeo.com/123456"));
        assert!(is_whitelisted_embed("https://player.vimeo.com/video/123"));
        assert!(is_whitelisted_embed("https://youtube.com/embed/abc123"));
    }

    #[test]
    fn render_embed_javascript_uri_rejected() {
        let blocks = vec![json!({
            "type": "embed",
            "data": { "embed": "javascript:alert('xss')" }
        })];
        let html = render_blocks(&blocks);
        assert!(
            !html.contains("href"),
            "javascript: URIs must not produce href links, got: {html}"
        );
        assert!(html.contains("<span>"));
    }

    #[test]
    fn html_escape_special_chars() {
        assert_eq!(html_escape("<>&\"'"), "&lt;&gt;&amp;&quot;&#x27;");
    }
}
