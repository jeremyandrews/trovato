//! Text format filter pipeline.
//!
//! Provides security filtering for text content based on format type. The
//! formats are stored (`content::text_format`); the three the kernel ships are
//! seeded with the definitions here:
//! - plain_text: HTML-escapes all content
//! - filtered_html: Allows safe tags, strips dangerous ones
//! - full_html: Trusted rich HTML, cleaned by [`TrustedHtmlFilter`] (a fixed,
//!   permissive ammonia allowlist). Never raw: see [`TrustedHtmlFilter`].
//!
//! It is also the kernel's one HTML sanitizer (B85b). Every ammonia allowlist
//! the kernel cleans with is a named [`Policy`] here, applied with
//! [`FilterPipeline::sanitize`], and [`strip_html`] is the one way to reduce
//! markup to its text. Nothing else in the kernel builds an ammonia cleaner:
//! a new caller picks a policy, or adds one here beside the others.

/// Trait for text filters in the pipeline.
pub trait TextFilter: Send + Sync {
    /// Filter name for debugging.
    fn name(&self) -> &str;

    /// Process the input text and return filtered output.
    fn process(&self, input: &str) -> String;
}

/// Pipeline of text filters applied in sequence.
pub struct FilterPipeline {
    filters: Vec<Box<dyn TextFilter>>,
}

impl FilterPipeline {
    /// Create a new empty pipeline.
    pub fn new() -> Self {
        Self {
            filters: Vec::new(),
        }
    }

    /// Add a filter to the pipeline.
    #[allow(clippy::should_implement_trait)] // builder pattern, not arithmetic
    pub fn add<F: TextFilter + 'static>(mut self, filter: F) -> Self {
        self.filters.push(Box::new(filter));
        self
    }

    /// Create pipeline for a specific format, as stored
    /// (`content::text_format`). An unknown format gets `plain_text`, the
    /// safest. Safe to use anywhere, including on a format string that
    /// originates from stored data or plugin input: every pipeline this
    /// builds, including a `none`-filter (`full_html`) format's, is cleaned by
    /// [`TrustedHtmlFilter`] before it is returned.
    pub fn for_format(format: &str) -> Self {
        match super::text_format::get(format) {
            Some(stored) => stored.pipeline(),
            None => Self::plain_text(),
        }
    }

    /// Create pipeline with permission check.
    ///
    /// If `has_full_html` is false and the format is the more permissive,
    /// unconfigured one (`full_html`), downgrades to `filtered_html`'s
    /// configured allowlist instead. Both are sanitized either way: this
    /// gates which allowlist applies, not whether one does.
    pub fn for_format_checked(format: &str, has_full_html: bool) -> Self {
        match super::text_format::get(format) {
            Some(stored)
                if stored.filter == super::text_format::FilterKind::None && !has_full_html =>
            {
                Self::for_format("filtered_html")
            }
            _ => Self::for_format(format),
        }
    }

    /// Create a plain text pipeline (escapes all HTML).
    pub fn plain_text() -> Self {
        Self::new().add(HtmlEscapeFilter).add(NewlineFilter)
    }

    /// Create a filtered HTML pipeline (allows safe tags).
    pub fn filtered_html() -> Self {
        Self::new().add(FilteredHtmlFilter).add(UrlFilter)
    }

    /// Create a full HTML pipeline: rich HTML, cleaned by
    /// [`TrustedHtmlFilter`]'s fixed, permissive allowlist. Never unfiltered.
    pub fn full_html() -> Self {
        Self::new().add(TrustedHtmlFilter)
    }

    /// Process text through all filters in the pipeline, then mark up its
    /// code and quotes (`content::readable`), which no filter would keep.
    pub fn process(&self, input: &str) -> String {
        let html = self
            .filters
            .iter()
            .fold(input.to_string(), |acc, filter| filter.process(&acc));
        super::readable::readable(html)
    }
}

impl Default for FilterPipeline {
    fn default() -> Self {
        Self::plain_text()
    }
}

/// Filter that escapes all HTML characters.
pub struct HtmlEscapeFilter;

impl TextFilter for HtmlEscapeFilter {
    fn name(&self) -> &str {
        "html_escape"
    }

    fn process(&self, input: &str) -> String {
        input
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
            .replace('"', "&quot;")
            .replace('\'', "&#x27;")
    }
}

/// Filter that converts newlines to <br> tags.
pub struct NewlineFilter;

impl TextFilter for NewlineFilter {
    fn name(&self) -> &str {
        "newline"
    }

    fn process(&self, input: &str) -> String {
        input.replace('\n', "<br>\n")
    }
}

/// Filter that allows safe HTML tags and strips dangerous ones using ammonia.
pub struct FilteredHtmlFilter;

impl FilteredHtmlFilter {
    /// List of allowed HTML tags: the code definition `filtered_html` is
    /// seeded with.
    pub(crate) const ALLOWED_TAGS: &'static [&'static str] = &[
        "p",
        "br",
        "strong",
        "b",
        "em",
        "i",
        "u",
        "s",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "ul",
        "ol",
        "li",
        "a",
        "blockquote",
        "pre",
        "code",
        "table",
        "caption",
        "thead",
        "tbody",
        "tr",
        "th",
        "td",
        "img",
        "hr",
        "span",
        "div",
    ];

    /// The attributes each tag allows, as declarations ([`AttributeDecl`]):
    /// a bare name allows any value, `class="language-*"` only the values
    /// listed. Highlighted code keeps its `language-*` and `hljs` classes and
    /// no other.
    ///
    /// Note: "rel" on `<a>` is managed by ammonia's `link_rel()` and must not
    /// appear here: ammonia panics if both are set.
    pub(crate) fn allowed_attributes(tag: &str) -> &'static [&'static str] {
        match tag {
            "a" => &["href", "title", "target"],
            "code" => &[r#"class="language-* hljs""#],
            "pre" => &[r#"class="language-*""#],
            "span" => &[r#"class="hljs-*""#],
            "img" => &["src", "alt", "title", "width", "height"],
            "td" | "th" => &["colspan", "rowspan"],
            _ => &[],
        }
    }

    /// The tags and declared attributes `filtered_html` is seeded with: one
    /// definition for the stored row and for [`Policy::FilteredHtml`].
    pub(crate) fn seeded() -> (Vec<String>, std::collections::BTreeMap<String, Vec<String>>) {
        let tags = Self::ALLOWED_TAGS
            .iter()
            .map(|t| (*t).to_string())
            .collect();
        let attributes = Self::ALLOWED_TAGS
            .iter()
            .filter(|tag| !Self::allowed_attributes(tag).is_empty())
            .map(|tag| {
                let declared = Self::allowed_attributes(tag);
                (
                    (*tag).to_string(),
                    declared.iter().map(|a| (*a).to_string()).collect(),
                )
            })
            .collect();
        (tags, attributes)
    }

    /// Check if a tag is allowed.
    fn is_allowed_tag(tag: &str) -> bool {
        Self::ALLOWED_TAGS.contains(&tag.to_lowercase().as_str())
    }
}

impl TextFilter for FilteredHtmlFilter {
    fn name(&self) -> &str {
        "filtered_html"
    }

    fn process(&self, input: &str) -> String {
        FilterPipeline::sanitize(Policy::FilteredHtml, input)
    }
}

/// One allowed attribute of a tag, as a format declares it: a name, and
/// either any value (`None`) or a list of allowed values, written
/// `class="language-* hljs"`. A value ending in `*` matches any value that
/// starts with what comes before it and has at least one character after;
/// any other value matches exactly.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AttributeDecl {
    pub(crate) name: String,
    pub(crate) values: Option<Vec<String>>,
}

impl AttributeDecl {
    /// Parse one declaration. The message says what to type instead.
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let Some((name, list)) = text.split_once('=') else {
            return Ok(Self {
                name: text.to_ascii_lowercase(),
                values: None,
            });
        };
        let name = name.trim().to_ascii_lowercase();
        let Some(list) = list
            .trim()
            .strip_prefix('"')
            .and_then(|l| l.strip_suffix('"'))
        else {
            return Err(format!(
                "Write the values of {name} in double quotes, like {name}=\"a b\"."
            ));
        };
        let mut values: Vec<String> = Vec::new();
        for value in list.split_whitespace() {
            if value == "*" {
                return Err(format!(
                    "A lone * allows every value: write {name} alone instead."
                ));
            }
            if value.contains(['"', '<', '>']) {
                return Err(format!(
                    "A value of {name} cannot contain a quote, < or >: '{value}'."
                ));
            }
            if value.find('*').is_some_and(|at| at + 1 != value.len()) {
                return Err(format!(
                    "A * may stand only at the end of a value of {name}: '{value}'."
                ));
            }
            if !values.iter().any(|v| v == value) {
                values.push(value.to_string());
            }
        }
        if values.is_empty() {
            return Err(format!(
                "{name}=\"\" lists no values: write {name} alone to allow any value."
            ));
        }
        Ok(Self {
            name,
            values: Some(values),
        })
    }

    /// Whether `value` is one of `allowed`.
    fn allows(allowed: &[String], value: &str) -> bool {
        allowed.iter().any(|a| match a.strip_suffix('*') {
            Some(prefix) => value.len() > prefix.len() && value.starts_with(prefix),
            None => a == value,
        })
    }
}

impl std::fmt::Display for AttributeDecl {
    /// The canonical stored form: `class="language-* hljs"`, or the bare name.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.values {
            Some(values) => write!(f, "{}=\"{}\"", self.name, values.join(" ")),
            None => f.write_str(&self.name),
        }
    }
}

/// What an `html` format keeps, ready to build an ammonia cleaner from: the
/// one place a format's tags and attribute declarations become a sanitizer, for
/// both a stored format and the code policy.
struct HtmlRules {
    tags: Vec<String>,
    /// Attribute names kept, by tag.
    names: std::collections::BTreeMap<String, Vec<String>>,
    /// The values allowed, by tag then attribute, for the attributes that
    /// declared a list. A bare declaration has no entry: any value stays.
    values: std::sync::Arc<
        std::collections::HashMap<String, std::collections::HashMap<String, Vec<String>>>,
    >,
}

impl HtmlRules {
    /// Rules keeping `tags` and, for each, its declared `attributes`.
    ///
    /// Names ammonia would refuse to build with (`script` and `style`, whose
    /// content it always removes, and `rel` on `<a>`, which it sets itself),
    /// `style` and `on*` attributes, which are never kept, and declarations
    /// that do not parse are dropped here as well as refused when a format is
    /// saved, so a format that reached the table some other way cannot panic a
    /// render. An attribute declared twice with different values on one tag is
    /// dropped, as saving such a format is refused.
    fn new(tags: &[String], attributes: &std::collections::BTreeMap<String, Vec<String>>) -> Self {
        use std::collections::{BTreeMap, HashMap};
        let tags: Vec<String> = tags
            .iter()
            .map(|t| t.to_ascii_lowercase())
            .filter(|t| !super::text_format::FORBIDDEN_TAGS.contains(&t.as_str()))
            .collect();
        let mut names = BTreeMap::new();
        let mut values: HashMap<String, HashMap<String, Vec<String>>> = HashMap::new();
        for (tag, declared) in attributes.iter().filter(|(tag, _)| tags.contains(tag)) {
            let parsed: Vec<AttributeDecl> = declared
                .iter()
                .filter_map(|d| AttributeDecl::parse(d).ok())
                .filter(|d| {
                    !(tag == "a" && d.name == "rel")
                        && d.name != "style"
                        && !d.name.starts_with("on")
                })
                .collect();
            let merged: BTreeMap<String, Option<Vec<String>>> = parsed
                .iter()
                .filter(|d| parsed.iter().all(|o| o.name != d.name || *o == **d))
                .map(|d| (d.name.clone(), d.values.clone()))
                .collect();
            if merged.is_empty() {
                continue;
            }
            names.insert(tag.clone(), merged.keys().cloned().collect());
            for (name, list) in merged {
                if let Some(list) = list {
                    values.entry(tag.clone()).or_default().insert(name, list);
                }
            }
        }
        Self {
            tags,
            names,
            values: std::sync::Arc::new(values),
        }
    }

    /// The cleaner: names to `tag_attributes`, and a filter that applies the
    /// declared values. For `class` each token is kept on its own and an
    /// attribute left with none is removed; any other attribute's whole value
    /// must match.
    fn builder(&self) -> ammonia::Builder<'_> {
        let values = std::sync::Arc::clone(&self.values);
        let mut builder = ammonia::Builder::default();
        builder
            .tags(self.tags.iter().map(String::as_str).collect())
            .tag_attributes(
                self.names
                    .iter()
                    .map(|(tag, names)| (tag.as_str(), names.iter().map(String::as_str).collect()))
                    .collect(),
            )
            .attribute_filter(move |element, attribute, value| {
                let Some(allowed) = values.get(element).and_then(|a| a.get(attribute)) else {
                    return Some(value.into());
                };
                if attribute == "class" {
                    let mut tokens = value.split_whitespace();
                    if tokens.clone().all(|t| AttributeDecl::allows(allowed, t)) {
                        return tokens.next().map(|_| value.into());
                    }
                    let kept: Vec<&str> = tokens
                        .filter(|token| AttributeDecl::allows(allowed, token))
                        .collect();
                    (!kept.is_empty()).then(|| kept.join(" ").into())
                } else {
                    AttributeDecl::allows(allowed, value).then(|| value.into())
                }
            })
            .link_rel(Some("noopener noreferrer"));
        builder
    }
}

/// The attributes an `html` format keeps on every tag, declared or not:
/// ammonia's own defaults, which [`HtmlRules::builder`] leaves as they are.
pub(crate) const GENERIC_ATTRIBUTES: &[&str] = &["lang", "title"];

/// Filter that keeps only a configured set of tags and attributes: what a
/// stored format with the `html` filter applies. With `filtered_html`'s seeded
/// lists it is [`FilteredHtmlFilter`].
pub struct ConfiguredHtmlFilter {
    rules: HtmlRules,
}

impl ConfiguredHtmlFilter {
    /// A filter keeping `tags` and, for each, the attributes it declares
    /// (`href`, or `class="language-*"` for a list of allowed values).
    pub fn new(
        tags: &[String],
        attributes: &std::collections::BTreeMap<String, Vec<String>>,
    ) -> Self {
        Self {
            rules: HtmlRules::new(tags, attributes),
        }
    }
}

impl TextFilter for ConfiguredHtmlFilter {
    fn name(&self) -> &str {
        "configured_html"
    }

    fn process(&self, input: &str) -> String {
        self.rules.builder().clean(input).to_string()
    }
}

/// Renders Markdown with the kernel's one Markdown renderer
/// ([`crate::theme::render_markdown`], whose output is cleaned by
/// [`Policy::Markdown`]). Headings start at `<h1>`. Added by B297c.
pub struct MarkdownFilter;

impl TextFilter for MarkdownFilter {
    fn name(&self) -> &str {
        "markdown"
    }

    fn process(&self, input: &str) -> String {
        crate::theme::render_markdown(input, 1)
    }
}

/// CSS properties kept in a `style` attribute on `full_html` content: enough
/// to reproduce legacy presentational markup (text color and weight, table
/// and cell layout, spacing) without positioning or anything that can load
/// or execute remote content (no `position`, `behavior`, `-moz-binding` or
/// `background-image`). Box layout is allowed, so a negative `margin`, a
/// `float` or a large `width` can still move an element over its
/// neighbours: this list is for markup an author trusted with `full_html`
/// wrote, not for confining it. Passed to ammonia's
/// `filter_style_properties`, which filters by property name only; value
/// safety is handled separately, see [`strip_dangerous_style_values`].
const TRUSTED_STYLE_PROPERTIES: &[&str] = &[
    "color",
    "background-color",
    "font-family",
    "font-size",
    "font-style",
    "font-weight",
    "text-align",
    "text-decoration",
    "vertical-align",
    "width",
    "height",
    "border",
    "border-collapse",
    "border-color",
    "border-style",
    "border-width",
    "padding",
    "padding-top",
    "padding-right",
    "padding-bottom",
    "padding-left",
    "margin",
    "margin-top",
    "margin-right",
    "margin-bottom",
    "margin-left",
    "float",
    "clear",
    "list-style-type",
    "white-space",
];

/// Substrings that make a `style` declaration's value dangerous no matter
/// which allowlisted property carries it: ammonia's `filter_style_properties`
/// only filters by property name, so this is the value-level backstop
/// (checked case-insensitively, and with internal whitespace removed first so
/// `url (...)` or `javascript :` cannot dodge the check by splitting the
/// keyword from its delimiter).
const DANGEROUS_STYLE_VALUE_PATTERNS: &[&str] = &["url(", "expression(", "javascript:", "\\", "/*"];

/// Drops any declaration from a `style` attribute value whose value contains
/// a [`DANGEROUS_STYLE_VALUE_PATTERNS`] substring, keeping the rest. None of
/// `TRUSTED_STYLE_PROPERTIES` legitimately needs a `url(...)`, an old-IE
/// `expression(...)`, a `javascript:` scheme, a backslash escape or a `/*`
/// comment, so a declaration containing one is dropped outright rather than
/// repaired.
///
/// Each kept declaration's property name is lowercased. CSS property names
/// are case-insensitive, but ammonia's `filter_style_properties`, which runs
/// on this function's output, matches them exactly, so `COLOR: red` from an
/// older editor would otherwise lose its color.
fn strip_dangerous_style_values(value: &str) -> String {
    value
        .split(';')
        .map(str::trim)
        .filter(|decl| !decl.is_empty())
        .map(|decl| match decl.split_once(':') {
            Some((property, rest)) => format!("{}:{rest}", property.to_ascii_lowercase()),
            None => decl.to_string(),
        })
        .filter(|decl| {
            let value_part = decl.split_once(':').map_or(decl.as_str(), |(_, v)| v);
            let normalized: String = value_part
                .chars()
                .filter(|c| !c.is_whitespace())
                .flat_map(char::to_lowercase)
                .collect();
            !DANGEROUS_STYLE_VALUE_PATTERNS
                .iter()
                .any(|pattern| normalized.contains(pattern))
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// The origin (scheme, host and port) of the site's own `SITE_URL`, set once
/// at start-up by [`set_site_origin`]. [`site_relative_action`] accepts an
/// absolute form action on this origin; unset (a unit test, a tool that never
/// builds an `AppState`), only a site path is accepted.
static SITE_ORIGIN: std::sync::OnceLock<url::Origin> = std::sync::OnceLock::new();

/// Record the site's own origin from `site_url` (the configured `SITE_URL`),
/// so the `full_html` policy keeps a form `action` on that origin. The first
/// call wins; a URL that does not parse, or has no host, records nothing.
pub fn set_site_origin(site_url: &str) {
    if let Ok(url) = url::Url::parse(site_url) {
        let origin = url.origin();
        if origin.is_tuple() {
            let _ = SITE_ORIGIN.set(origin);
        }
    }
}

/// Whether `value` is a path on this site: a single leading `/`, not the
/// protocol-relative `//` nor the equivalent `/\`.
fn is_site_path(value: &str) -> bool {
    value.starts_with('/') && !value.starts_with("//") && !value.starts_with("/\\")
}

/// A `full_html` `<form action="…">`, written as a path on this site, or
/// `None` to drop the attribute. Kept: a site path (see [`is_site_path`]), and
/// an absolute URL whose scheme, host and port are the site's own
/// ([`set_site_origin`]), written out as the path, query and fragment it
/// names. Dropped: every other absolute URL, a protocol-relative address, a
/// `javascript:` or other scheme, and a relative path with no leading `/`
/// (`./search`, `search`), which resolves against whatever page the form is
/// on rather than one stable search route.
///
/// Every ASCII tab, carriage return and line feed is removed before the value
/// is judged. A browser strips exactly those three characters from a URL
/// wherever they occur, not only at its ends, before resolving it: the same
/// trick that smuggles a `javascript:` URL past a naive filter as
/// `java{tab}script:`. Checking `value` as written and keeping it unchanged
/// would let `/{tab}/evil.example` through (it still starts with one `/`),
/// while a browser, having stripped the tab, resolves it as `//evil.example`,
/// a protocol-relative address that is not this site at all. Returning the
/// cleaned string rather than `value` itself means the removed characters
/// cannot survive into the page.
fn site_relative_action(value: &str) -> Option<String> {
    site_action(value, SITE_ORIGIN.get())
}

/// [`site_relative_action`] against `origin`, the site's own.
fn site_action(value: &str, origin: Option<&url::Origin>) -> Option<String> {
    let cleaned: String = value
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n'))
        .collect();
    let trimmed = cleaned.trim();
    if is_site_path(trimmed) {
        return Some(trimmed.to_string());
    }
    let origin = origin.filter(|o| o.is_tuple())?;
    let url = url::Url::parse(trimmed).ok()?;
    if url.origin() != *origin {
        return None;
    }
    let mut path = url.path().to_string();
    if let Some(query) = url.query() {
        path.push('?');
        path.push_str(query);
    }
    if let Some(fragment) = url.fragment() {
        path.push('#');
        path.push_str(fragment);
    }
    // `https://site//evil.example` is on the site's origin, but its path
    // alone would be read as the protocol-relative `//evil.example`.
    is_site_path(&path).then_some(path)
}

/// A `full_html` `<form method="…">`: `get` for a GET form, however it is
/// written, and `dialog` for any other method. A `dialog` form outside a
/// `<dialog>` submits nothing, so a pasted POST form (a login, a sign-up)
/// renders but cannot send anything. Dropping its `method` instead would make
/// it a GET form and put values meant for a request body into a URL, where
/// they reach browser history and request logs.
fn form_method(value: &str) -> &'static str {
    if value.trim().eq_ignore_ascii_case("get") {
        "get"
    } else {
        "dialog"
    }
}

/// Whether `value` is a list of element ids, as `aria-labelledby` and
/// `aria-describedby` take: one or more whitespace-separated tokens of
/// letters, digits, `-`, `_`, `:` and `.`.
fn is_id_reference_list(value: &str) -> bool {
    let mut tokens = value.split_ascii_whitespace().peekable();
    tokens.peek().is_some()
        && tokens.all(|token| {
            token
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
        })
}

/// The ammonia builder [`TrustedHtmlFilter`] cleans with: built once, not per
/// call. Ammonia's default tag and attribute allowlist (ordinary article
/// markup: `div`, `span`, `figure`, `table`, headings, lists, images and the
/// rest), plus:
/// - `class`, `id` and `style` on every tag, `style` kept only to
///   [`TRUSTED_STYLE_PROPERTIES`] with dangerous values stripped by
///   [`strip_dangerous_style_values`]
/// - `target` and `name` on `a`
/// - the `font` tag with `color`, `face` and `size`
/// - `border`, `hspace`, `vspace` and `align` on `img` (ammonia's default
///   already keeps `align`)
/// - `border`, `cellpadding`, `cellspacing`, `width`, `bgcolor` on `table`
///   (ammonia's default already keeps `align`)
/// - `valign`, `width`, `height`, `bgcolor`, `nowrap` on `td` and `th`
///   (ammonia's default already keeps `align`)
/// - a plain GET search form (B343), so a tile or page imported from a site
///   that drew its search box as raw HTML (Drupal's "search" block) still
///   works once sanitized: `form` (`action`, checked by
///   [`site_relative_action`]; `method`, kept as `get` for a GET form and
///   written as `dialog` for any other, by [`form_method`]; `role`,
///   `aria-label`), `input` (`name`, `value`, `placeholder`, `size`,
///   `maxlength`, `aria-label`; `type`, kept only as `text`, `search`,
///   `submit`, `checkbox` or `radio`), `button` (`aria-label`; `type`, kept
///   only as `submit`), `label` (`for`, `aria-label`), and `select`,
///   `option`, `fieldset`, `legend` with no attributes of their own beyond the
///   ones every tag gets. `form`, `input` and `button` also keep
///   `aria-labelledby` and `aria-describedby`, each only when its value is a
///   list of element ids ([`is_id_reference_list`]). Ammonia allowlists one
///   attribute name at a time, with no per-tag prefix match, so these are the
///   `aria-*` attributes a labelled search form uses, enumerated.
///
/// `rel="noopener noreferrer"` is set on every link, using ammonia's default
/// URL schemes. `script` and `style` elements and their content are always
/// removed by ammonia's defaults, as is every `on*` attribute and a
/// `javascript:` or `data:` URL, on a form's `action` exactly as on an `a`'s
/// `href`, since ammonia treats both as URL attributes before this builder
/// sees them at all. An off-site `action`, or an `input` of a type not listed
/// above, loses that attribute rather than the whole element: the browser
/// then falls back to its default (the current page; a plain text box). A
/// form with a method other than GET keeps its markup but submits nothing
/// (`method="dialog"`).
static TRUSTED_HTML_BUILDER: std::sync::LazyLock<ammonia::Builder<'static>> =
    std::sync::LazyLock::new(|| {
        let mut builder = ammonia::Builder::default();
        builder
            .add_tags([
                "font", "form", "input", "button", "label", "select", "option", "fieldset",
                "legend",
            ])
            .add_generic_attributes(["class", "id", "style"])
            .add_tag_attributes("a", ["target", "name"])
            .add_tag_attributes("font", ["color", "face", "size"])
            .add_tag_attributes("img", ["border", "hspace", "vspace"])
            .add_tag_attributes(
                "table",
                ["border", "cellpadding", "cellspacing", "width", "bgcolor"],
            )
            .add_tag_attributes(
                "form",
                [
                    "action",
                    "method",
                    "role",
                    "aria-label",
                    "aria-labelledby",
                    "aria-describedby",
                ],
            )
            .add_tag_attributes(
                "input",
                [
                    "name",
                    "value",
                    "placeholder",
                    "size",
                    "maxlength",
                    "aria-label",
                    "aria-labelledby",
                    "aria-describedby",
                ],
            )
            .add_tag_attribute_values(
                "input",
                "type",
                ["text", "search", "submit", "checkbox", "radio"],
            )
            .add_tag_attributes(
                "button",
                ["aria-label", "aria-labelledby", "aria-describedby"],
            )
            .add_tag_attribute_values("button", "type", ["submit"])
            .add_tag_attributes("label", ["for", "aria-label"])
            .add_tag_attributes("select", ["aria-label"])
            .add_tag_attributes("option", ["aria-label"])
            .add_tag_attributes("fieldset", ["aria-label"])
            .add_tag_attributes("legend", ["aria-label"])
            .filter_style_properties(TRUSTED_STYLE_PROPERTIES.iter().copied().collect())
            .attribute_filter(|element, attribute, value| {
                if attribute == "style" {
                    Some(strip_dangerous_style_values(value).into())
                } else if element == "form" && attribute == "action" {
                    site_relative_action(value).map(std::borrow::Cow::Owned)
                } else if element == "form" && attribute == "method" {
                    Some(form_method(value).into())
                } else if matches!(attribute, "aria-labelledby" | "aria-describedby") {
                    is_id_reference_list(value).then(|| value.into())
                } else {
                    Some(value.into())
                }
            })
            .link_rel(Some("noopener noreferrer"));
        for tag in ["td", "th"] {
            builder.add_tag_attributes(tag, ["valign", "width", "height", "bgcolor", "nowrap"]);
        }
        builder
    });

/// Filter for `full_html`: rich, trusted HTML cleaned by a fixed, permissive
/// ammonia allowlist. "Trusted" means *rich*, never *raw*: whatever the
/// `use full_html` permission let an author write, this still strips a
/// `<script>`, an event handler and a `javascript:`/`data:` URL, so no stored
/// value — however it reached storage — can ever put one on a page. Since
/// B343 it also keeps a plain GET search form, the one shape of `<form>` a
/// site migrated onto the kernel is likely to have pasted into a `full_html`
/// tile or page. A POST form is made inert, and an off-site `action` is
/// dropped (see the `TRUSTED_HTML_BUILDER` static beside this type).
pub struct TrustedHtmlFilter;

impl TextFilter for TrustedHtmlFilter {
    fn name(&self) -> &str {
        "trusted_html"
    }

    fn process(&self, input: &str) -> String {
        FilterPipeline::sanitize(Policy::TrustedHtml, input)
    }
}

// =============================================================================
// Sanitizer policies (B85b)
// =============================================================================

/// The kernel's HTML sanitizer policies, by name.
///
/// Each is one ammonia allowlist, built once. Before B85b five of them were
/// built where they were used (the page builder, the Markdown filter, the
/// block editor, block rendering, `responsive_image`) and two copies of the
/// tag stripper lived in different services; their allowlists are unchanged
/// here, and `sanitizer_policies.txt` beside this file records each one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Policy {
    /// ammonia's defaults: ordinary article markup (headings, lists, tables,
    /// images, links) with `title` and `lang`, and no `class`, `id` or
    /// `style`. The block editor's text fields and a block's rich text.
    Basic,
    /// `filtered_html`'s seeded allowlist: `FilteredHtmlFilter`'s tags and
    /// their attributes.
    FilteredHtml,
    /// `full_html`: [`TrustedHtmlFilter`]'s rich allowlist.
    TrustedHtml,
    /// A page builder component's rendered HTML: [`Policy::Basic`] with
    /// `class`, the semantic tags components use, a YouTube embed's
    /// `iframe`, ids prefixed `pb-` with every reference to one rewritten to
    /// match, and the ARIA state attributes. No `style`.
    PageBuilder,
    /// The `markdown` filter's output: [`Policy::Basic`] with a code block's
    /// language and token classes, table cell alignment classes,
    /// footnote ids and disabled task list checkboxes.
    Markdown,
    /// Display markup (`docs/design/display.md`, section 6), and a plugin's
    /// item view output: [`Policy::PageBuilder`] plus what display markup
    /// needs and nothing that runs or styles. `picture`, `source`, the
    /// image's `srcset` family, `button`, `dialog`, `time`, media players,
    /// prefixed ids, `tabindex` of `0` or `-1`, `hidden`, `inert`, the ARIA
    /// state attributes, `data-*` and `rel` from an allowlist. No `style`,
    /// event handler, `script`, `form` or `target`.
    Display,
    /// A spread's drawn markup (`docs/design/display.md`, sections 4 and 8):
    /// [`Policy::Display`] with ids kept as the spread wrote them, since a
    /// spread names its own rows (`id`, `aria-controls`, `href="#..."`) for
    /// its behaviour and pager. Every spread, kernel and plugin, passes it
    /// ([`crate::display::spread_render`]). An attribute holding
    /// [`SPREAD_SLOT_MARK`] is dropped, so a row slot a template printed
    /// inside an attribute never becomes markup there.
    Spread,
}

/// The character that marks a row's slot in a spread's markup while it is
/// cleaned (a private use character no template or value writes on
/// purpose); see [`Policy::Spread`].
pub const SPREAD_SLOT_MARK: char = '\u{E000}';

/// The character that marks where the kernel's drawn markup (a referenced
/// listing, an item drawn as a card) goes in a page builder component while
/// it is cleaned; see [`crate::content::page_builder`]. [`Policy::PageBuilder`]
/// drops an attribute holding it, so it survives cleaning only as text.
pub const PAGE_BUILDER_SLOT_MARK: char = '\u{E001}';

impl Policy {
    fn builder(self) -> &'static ammonia::Builder<'static> {
        match self {
            Self::Basic => &BASIC_BUILDER,
            Self::FilteredHtml => &FILTERED_HTML_BUILDER,
            Self::TrustedHtml => &TRUSTED_HTML_BUILDER,
            Self::PageBuilder => &PAGE_BUILDER_BUILDER,
            Self::Markdown => &MARKDOWN_BUILDER,
            Self::Display => &DISPLAY_BUILDER,
            Self::Spread => &SPREAD_BUILDER,
        }
    }
}

impl FilterPipeline {
    /// Clean `html` with `policy`: whatever it does not allow is removed, and
    /// a `<script>`, an event handler or a `javascript:` URL never survives any
    /// of them.
    pub fn sanitize(policy: Policy, html: &str) -> String {
        policy.builder().clean(html).to_string()
    }
}

/// The text of `html`, every tag removed (with the content of `<script>` and
/// `<style>`). Unclosed tags, comments and self-closing tags are handled as a
/// browser would, which a hand-written stripper gets wrong.
///
/// The result is still HTML-escaped (`&` comes back as `&amp;`), as it is
/// written out by a serializer: a caller that escapes again decodes it first,
/// as `content::page_meta::text_of` does.
pub fn strip_html(html: &str) -> String {
    TEXT_ONLY_BUILDER.clean(html).to_string()
}

/// [`strip_html`]'s cleaner: no tag allowed.
static TEXT_ONLY_BUILDER: std::sync::LazyLock<ammonia::Builder<'static>> =
    std::sync::LazyLock::new(|| {
        let mut builder = ammonia::Builder::default();
        builder.tags(std::collections::HashSet::new());
        builder
    });

/// [`Policy::Basic`]: ammonia's defaults, as `ammonia::clean` uses them.
static BASIC_BUILDER: std::sync::LazyLock<ammonia::Builder<'static>> =
    std::sync::LazyLock::new(ammonia::Builder::default);

/// [`Policy::FilteredHtml`].
///
/// Note: "rel" on `<a>` is managed by ammonia's `link_rel()` and must not be
/// in [`FilteredHtmlFilter::allowed_attributes`]: ammonia panics if both are
/// set.
static FILTERED_HTML_BUILDER: std::sync::LazyLock<ammonia::Builder<'static>> =
    std::sync::LazyLock::new(|| {
        let (tags, attributes) = FilteredHtmlFilter::seeded();
        // Leaked once: the builder borrows its rules for the life of the process.
        Box::leak(Box::new(HtmlRules::new(&tags, &attributes))).builder()
    });

/// [`Policy::PageBuilder`].
///
/// `class` everywhere (components style themselves with their own and their
/// declared variant classes), the semantic tags components use, and standard
/// formatting. No `style`: inline CSS from a prop is how a page builder
/// becomes a CSS injection surface (BL-67), so it is not allowed at all.
static PAGE_BUILDER_BUILDER: std::sync::LazyLock<ammonia::Builder<'static>> =
    std::sync::LazyLock::new(|| {
        let mut builder = ammonia::Builder::default();
        builder.add_generic_attributes(["class"]);
        builder.add_tags([
            "section",
            "aside",
            "details",
            "summary",
            "article",
            "figure",
            "figcaption",
            "nav",
            "iframe",
        ]);
        // A YouTube embed's attributes.
        builder.add_tag_attributes(
            "iframe",
            [
                "src",
                "title",
                "frameborder",
                "allow",
                "allowfullscreen",
                "loading",
            ],
        );
        builder.add_tag_attributes("img", ["loading"]);
        // `name` on details, for an accordion where one opens at a time.
        builder.add_tag_attributes("details", ["name"]);
        // A link field may open in a new tab; `_blank` is the one value
        // allowed, and the default rel="noopener noreferrer" goes with it.
        builder.add_tag_attribute_values("a", "target", ["_blank"]);
        builder.add_generic_attributes(["aria-label", "role", "lang", "id"]);
        builder.add_generic_attributes(DISPLAY_ARIA.iter().copied());
        // Every `id` is prefixed (a component cannot avoid it), and whatever
        // names one is too, so a control and its panel, or a link and its
        // heading, still match after cleaning. An attribute holding
        // [`PAGE_BUILDER_SLOT_MARK`] is dropped, so a marker a template printed
        // inside a tag never becomes drawn markup there.
        builder.id_prefix(Some(PAGE_BUILDER_ID_PREFIX));
        builder.attribute_filter(|_element, attribute, value| match attribute {
            _ if value.contains(PAGE_BUILDER_SLOT_MARK)
                || attribute.contains(PAGE_BUILDER_SLOT_MARK) =>
            {
                None
            }
            "aria-controls" | "aria-labelledby" | "aria-describedby" => Some(
                value
                    .split_whitespace()
                    .map(|id| prefixed_id(PAGE_BUILDER_ID_PREFIX, id))
                    .collect::<Vec<_>>()
                    .join(" ")
                    .into(),
            ),
            "href" if value.len() > 1 && value.starts_with('#') => {
                Some(format!("#{}", prefixed_id(PAGE_BUILDER_ID_PREFIX, &value[1..])).into())
            }
            _ => Some(value.into()),
        });
        builder
    });

/// The prefix [`Policy::PageBuilder`] gives every `id`.
pub const PAGE_BUILDER_ID_PREFIX: &str = "pb-";

/// `id` with `prefix`, once.
fn prefixed_id(prefix: &str, id: &str) -> String {
    if id.starts_with(prefix) {
        id.to_string()
    } else {
        format!("{prefix}{id}")
    }
}

/// The `rel` values [`Policy::Display`] keeps.
pub(crate) const DISPLAY_REL_ALLOWED: &[&str] = &[
    "prev",
    "next",
    "up",
    "nofollow",
    "noopener",
    "noreferrer",
    "sponsored",
    "ugc",
    "tag",
    "author",
];

/// The ARIA attributes [`Policy::Display`] keeps, beside `aria-label`.
const DISPLAY_ARIA: &[&str] = &[
    "aria-expanded",
    "aria-controls",
    "aria-current",
    "aria-sort",
    "aria-selected",
    "aria-orientation",
    "aria-roledescription",
    "aria-live",
    "aria-hidden",
    "aria-labelledby",
    "aria-describedby",
    "aria-disabled",
    "aria-modal",
];

/// [`Policy::Display`].
///
/// Built on the page builder's allowlist, without its `iframe`: a plugin's
/// view output may not frame another site on every item page. Two
/// departures from the design record's list, both stricter: `target` is not
/// kept (a `_blank` link needs `noopener` beside it, which an attribute
/// filter cannot see to add, and every current browser opens such a link
/// without an opener anyway, so the attribute is dropped rather than half
/// checked), and an `id` is kept only with the `display-` prefix ammonia
/// adds, so no fragment can claim an id the page itself uses.
static DISPLAY_BUILDER: std::sync::LazyLock<ammonia::Builder<'static>> =
    std::sync::LazyLock::new(|| display_builder(true));

/// [`Policy::Spread`]: [`Policy::Display`] with ids as written.
static SPREAD_BUILDER: std::sync::LazyLock<ammonia::Builder<'static>> =
    std::sync::LazyLock::new(|| display_builder(false));

/// The display allowlist, ids prefixed `display-` (with every reference to
/// one rewritten) when `prefix_ids`, else kept and any attribute holding
/// [`SPREAD_SLOT_MARK`] dropped.
fn display_builder(prefix_ids: bool) -> ammonia::Builder<'static> {
    {
        let mut builder = ammonia::Builder::default();
        builder.add_generic_attributes(["class"]);
        builder.add_tags([
            "section",
            "aside",
            "details",
            "summary",
            "article",
            "figure",
            "figcaption",
            "nav",
            "picture",
            "source",
            "button",
            "dialog",
            "time",
            "audio",
            "video",
            "track",
            "header",
            "footer",
        ]);
        builder.add_tag_attributes(
            "img",
            [
                "loading",
                "srcset",
                "sizes",
                "width",
                "height",
                "decoding",
                "fetchpriority",
            ],
        );
        builder.add_tag_attributes(
            "source",
            ["src", "srcset", "sizes", "type", "media", "width", "height"],
        );
        builder.add_tag_attributes("details", ["name", "open"]);
        builder.add_tag_attributes("button", ["type"]);
        builder.add_tag_attributes("dialog", ["open"]);
        builder.add_tag_attributes("time", ["datetime"]);
        for media in ["audio", "video"] {
            builder.add_tag_attributes(
                media,
                [
                    "src",
                    "controls",
                    "muted",
                    "loop",
                    "preload",
                    "playsinline",
                    "autoplay",
                    "poster",
                    "width",
                    "height",
                ],
            );
        }
        builder.add_tag_attributes("track", ["src", "kind", "srclang", "label", "default"]);
        builder.add_tag_attributes("a", ["rel"]);
        builder.link_rel(None);
        builder.add_generic_attributes([
            "aria-label",
            "role",
            "lang",
            "id",
            "tabindex",
            "hidden",
            "inert",
        ]);
        builder.add_generic_attributes(DISPLAY_ARIA.iter().copied());
        builder.generic_attribute_prefixes(["data-"].into_iter().collect());
        if !prefix_ids {
            builder.attribute_filter(|_element, attribute, value| {
                // A slot printed in an attribute's value or name: drop the
                // attribute, so drawn markup never lands inside a tag.
                if value.contains(SPREAD_SLOT_MARK) || attribute.contains(SPREAD_SLOT_MARK) {
                    return None;
                }
                match attribute {
                    "rel" => {
                        let kept: Vec<&str> = value
                            .split_whitespace()
                            .filter(|token| {
                                DISPLAY_REL_ALLOWED
                                    .iter()
                                    .any(|allowed| token.eq_ignore_ascii_case(allowed))
                            })
                            .collect();
                        if kept.is_empty() {
                            None
                        } else {
                            Some(kept.join(" ").into())
                        }
                    }
                    "tabindex" => {
                        matches!(value.trim(), "0" | "-1").then(|| value.trim().to_string().into())
                    }
                    _ => Some(value.into()),
                }
            });
            return builder;
        }
        builder.id_prefix(Some(DISPLAY_ID_PREFIX));
        builder.attribute_filter(|_element, attribute, value| match attribute {
            "rel" => {
                let kept: Vec<&str> = value
                    .split_whitespace()
                    .filter(|token| {
                        DISPLAY_REL_ALLOWED
                            .iter()
                            .any(|allowed| token.eq_ignore_ascii_case(allowed))
                    })
                    .collect();
                if kept.is_empty() {
                    None
                } else {
                    Some(kept.join(" ").into())
                }
            }
            "tabindex" => {
                matches!(value.trim(), "0" | "-1").then(|| value.trim().to_string().into())
            }
            // Every id is prefixed, so whatever names one is too: a control
            // and the panel it names still match after cleaning.
            "aria-controls" | "aria-labelledby" | "aria-describedby" => Some(
                value
                    .split_whitespace()
                    .map(display_id)
                    .collect::<Vec<_>>()
                    .join(" ")
                    .into(),
            ),
            "href" if value.len() > 1 && value.starts_with('#') => {
                Some(format!("#{}", display_id(&value[1..])).into())
            }
            _ => Some(value.into()),
        });
        builder
    }
}

/// The prefix [`Policy::Display`] gives every `id`.
const DISPLAY_ID_PREFIX: &str = "display-";

/// `id` as [`Policy::Display`] leaves it: prefixed, once.
fn display_id(id: &str) -> String {
    prefixed_id(DISPLAY_ID_PREFIX, id)
}

/// [`Policy::Markdown`].
///
/// ammonia's defaults strip every `class`, which is what made a highlighted
/// code block impossible: `pulldown_cmark` renders a fenced ```` ```rust ````
/// block as `<code class="language-rust">`, the class was removed, and no
/// highlighter could then tell what language the block was.
///
/// `class` is allowed back on `code`, `span`, `th`, `td`, `sup` and `div`,
/// and only for the values [`crate::theme::is_allowed_markdown_class`]
/// accepts for that element: a language on `code`, a highlighted token's
/// `tok-` class on a `span`, and the classes the extensions below write on
/// the other four. Everything else is unchanged from ammonia's defaults, so
/// any other class, a `style` attribute, an `onclick` and a `<script>` are
/// all still removed.
///
/// The Markdown extensions the renderer turns on add exactly what they write
/// and nothing more. Tables, `<del>` and `<sup>` are in ammonia's defaults
/// already. Column alignment is a class on `th` and `td`, never an inline
/// `style`. Footnotes keep their classes and their `fn-<n>` / `fnref-<n>` ids.
/// A task list marker is an `<input>`, and every `<input>` that leaves here is
/// disabled, whatever the source said: `disabled` is forced rather than read,
/// `type` is kept only when it is `checkbox`, and `checked` is the one other
/// attribute allowed.
static MARKDOWN_BUILDER: std::sync::LazyLock<ammonia::Builder<'static>> =
    std::sync::LazyLock::new(|| {
        use crate::theme::{is_allowed_markdown_class, is_allowed_markdown_id};
        let mut builder = ammonia::Builder::default();
        for tag in ["code", "span", "th", "td", "sup"] {
            builder.add_tag_attributes(tag, ["class"]);
        }
        builder.add_tag_attributes("div", ["class", "id"]);
        builder.add_tag_attributes("a", ["id"]);
        // `disabled` is the one forced attribute. ammonia keeps forced
        // attributes in a HashMap and writes them in its iteration order,
        // which changes from process to process, so forcing `type` as well
        // would make the same Markdown render as different bytes on
        // different runs.
        builder.add_tags(["input"]);
        builder.add_tag_attributes("input", ["checked"]);
        builder.add_tag_attribute_values("input", "type", ["checkbox"]);
        builder.set_tag_attribute_value("input", "disabled", "");
        builder.attribute_filter(|element, attribute, value| match attribute {
            "class" => {
                let kept: Vec<&str> = value
                    .split_whitespace()
                    .filter(|class| is_allowed_markdown_class(element, class))
                    .collect();
                // No surviving class means no attribute, rather than `class=""`.
                if kept.is_empty() {
                    None
                } else {
                    Some(kept.join(" ").into())
                }
            }
            "id" => is_allowed_markdown_id(element, value).then(|| value.into()),
            _ => Some(value.into()),
        });
        builder
    });

/// Filter that converts URLs to clickable links.
pub struct UrlFilter;

impl TextFilter for UrlFilter {
    fn name(&self) -> &str {
        "url"
    }

    fn process(&self, input: &str) -> String {
        // Simple URL matching - we check context manually
        // Note: This is a simplified approach; a proper implementation would use a parser
        // Infallible: static regex literal, compile cannot fail
        #[allow(clippy::unwrap_used)]
        let url_re = regex::Regex::new(r#"(https?://[^\s<>"']+)"#).unwrap();

        // We'll use a stateful replacement to avoid converting URLs that are already in href/src
        let mut result = String::new();
        let mut last_end = 0;

        for caps in url_re.captures_iter(input) {
            // Infallible: capture group 0 always exists on a regex match
            #[allow(clippy::unwrap_used)]
            let mat = caps.get(0).unwrap();
            let start = mat.start();
            let url = mat.as_str();

            // Check if this URL is already in an href or src attribute
            let prefix = &input[..start];
            let is_in_attr = prefix.ends_with("href=\"")
                || prefix.ends_with("href='")
                || prefix.ends_with("src=\"")
                || prefix.ends_with("src='");

            result.push_str(&input[last_end..start]);

            if is_in_attr {
                // Already in an attribute, keep as-is
                result.push_str(url);
            } else {
                // Convert to link
                result.push_str(&format!(
                    r#"<a href="{url}" target="_blank" rel="noopener">{url}</a>"#
                ));
            }

            last_end = mat.end();
        }

        result.push_str(&input[last_end..]);
        result
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    //! Tests marked `SECURITY REGRESSION TEST` verify fixes for specific security
    //! findings from Epic 27. Do not remove without security review.

    use super::*;

    // SECURITY REGRESSION TEST — Story 27.1 (XSS): HTML escaping prevents script injection
    #[test]
    fn html_escape_filter() {
        let filter = HtmlEscapeFilter;
        assert_eq!(
            filter.process("<script>alert('xss')</script>"),
            "&lt;script&gt;alert(&#x27;xss&#x27;)&lt;/script&gt;"
        );
    }

    #[test]
    fn newline_filter() {
        let filter = NewlineFilter;
        assert_eq!(filter.process("line1\nline2"), "line1<br>\nline2");
    }

    // SECURITY REGRESSION TEST — Story 27.1 (XSS): ammonia strips <script> tags
    #[test]
    fn filtered_html_removes_scripts() {
        let filter = FilteredHtmlFilter;
        let input = "<p>Safe</p><script>alert('xss')</script><p>Also safe</p>";
        let output = filter.process(input);
        assert!(!output.contains("script"));
        assert!(output.contains("<p>Safe</p>"));
    }

    // SECURITY REGRESSION TEST — Story 27.1 (XSS): ammonia strips event handlers
    #[test]
    fn filtered_html_removes_event_handlers() {
        let filter = FilteredHtmlFilter;
        let input = r#"<a href="/page" onclick="alert('xss')">Link</a>"#;
        let output = filter.process(input);
        assert!(!output.contains("onclick"));
    }

    // SECURITY REGRESSION TEST — Story 27.1 (XSS): ammonia blocks javascript: URIs
    #[test]
    fn filtered_html_removes_javascript_urls() {
        let filter = FilteredHtmlFilter;
        let input = r#"<a href="javascript:alert('xss')">Link</a>"#;
        let output = filter.process(input);
        assert!(!output.contains("javascript:"));
    }

    #[test]
    fn url_filter_converts_urls() {
        let filter = UrlFilter;
        let input = "Check out https://example.com for more info.";
        let output = filter.process(input);
        assert!(output.contains(r#"<a href="https://example.com""#));
    }

    #[test]
    fn plain_text_pipeline() {
        let pipeline = FilterPipeline::plain_text();
        let input = "<script>alert('xss')</script>\nLine 2";
        let output = pipeline.process(input);
        assert!(!output.contains("<script>"));
        assert!(output.contains("<br>"));
    }

    #[test]
    fn filtered_html_pipeline() {
        let pipeline = FilterPipeline::filtered_html();
        let input = "<p>Hello</p><script>bad</script>";
        let output = pipeline.process(input);
        assert!(output.contains("<p>Hello</p>"));
        assert!(!output.contains("script"));
    }

    // SECURITY REGRESSION TEST — B151: full_html is cleaned, never raw
    #[test]
    fn full_html_pipeline_strips_script_and_style() {
        let pipeline = FilterPipeline::full_html();
        let input = "<script>alert('test')</script><style>body{}</style><p>Safe</p>";
        let output = pipeline.process(input);
        assert!(!output.contains("script"));
        assert!(!output.contains("style"));
        assert!(output.contains("<p>Safe</p>"));
    }

    #[test]
    fn filter_pipeline_default() {
        let pipeline = FilterPipeline::default();
        // Default should be plain_text (safest)
        let input = "<b>bold</b>";
        let output = pipeline.process(input);
        assert!(output.contains("&lt;b&gt;"));
    }

    #[test]
    fn filter_pipeline_for_unknown_format() {
        let pipeline = FilterPipeline::for_format("nonexistent");
        // Unknown format defaults to plain_text
        let input = "<i>italic</i>";
        let output = pipeline.process(input);
        assert!(output.contains("&lt;i&gt;"));
    }

    #[test]
    fn filtered_html_removes_onload() {
        let filter = FilteredHtmlFilter;
        let input = r#"<body onload="alert('xss')">content</body>"#;
        let output = filter.process(input);
        assert!(!output.contains("onload"));
    }

    #[test]
    fn filtered_html_removes_onerror() {
        let filter = FilteredHtmlFilter;
        let input = r#"<img src="x" onerror="alert('xss')">"#;
        let output = filter.process(input);
        assert!(!output.contains("onerror"));
    }

    #[test]
    fn url_filter_preserves_non_url_text() {
        let filter = UrlFilter;
        let input = "No URLs here, just plain text.";
        let output = filter.process(input);
        assert_eq!(input, output);
    }

    #[test]
    fn url_filter_http_url() {
        let filter = UrlFilter;
        let input = "Visit http://example.com for info.";
        let output = filter.process(input);
        assert!(output.contains(r#"<a href="http://example.com""#));
    }

    #[test]
    fn html_escape_all_chars() {
        let filter = HtmlEscapeFilter;
        let input = "<>&\"'";
        let output = filter.process(input);
        assert_eq!(output, "&lt;&gt;&amp;&quot;&#x27;");
    }

    #[test]
    fn filter_names() {
        assert_eq!(HtmlEscapeFilter.name(), "html_escape");
        assert_eq!(NewlineFilter.name(), "newline");
        assert_eq!(FilteredHtmlFilter.name(), "filtered_html");
        assert_eq!(UrlFilter.name(), "url");
    }

    #[test]
    fn filtered_html_preserves_allowed_attrs() {
        let filter = FilteredHtmlFilter;
        let input = r#"<a href="https://example.com" title="Example">Link</a>"#;
        let output = filter.process(input);
        assert!(output.contains(r#"href="https://example.com""#));
        assert!(output.contains(r#"title="Example""#));
    }

    #[test]
    fn filtered_html_strips_disallowed_attrs() {
        let filter = FilteredHtmlFilter;
        let input = r#"<p class="fancy" style="color:red">Text</p>"#;
        let output = filter.process(input);
        assert!(!output.contains("class"));
        assert!(!output.contains("style"));
        assert!(output.contains("<p>Text</p>"));
    }

    // SECURITY REGRESSION TEST — Story 27.1 (XSS): ammonia strips iframe and section
    #[test]
    fn filtered_html_strips_disallowed_tags() {
        let filter = FilteredHtmlFilter;
        let input = "<section><p>Keep</p><iframe src='evil'></iframe></section>";
        let output = filter.process(input);
        assert!(output.contains("<p>Keep</p>"));
        assert!(!output.contains("iframe"));
        assert!(!output.contains("section"));
    }

    // SECURITY REGRESSION TEST — Story 27.1 (XSS): complex XSS vectors (SVG, data URI)
    #[test]
    fn filtered_html_complex_xss_payloads() {
        let filter = FilteredHtmlFilter;

        // SVG-based XSS
        let input = r#"<svg onload="alert(1)"><circle r="50"/></svg>"#;
        let output = filter.process(input);
        assert!(!output.contains("svg"));
        assert!(!output.contains("onload"));
        assert!(!output.contains("alert"));

        // Nested script in attributes
        let input = r#"<img src=x onerror="alert('xss')">"#;
        let output = filter.process(input);
        assert!(!output.contains("onerror"));

        // data: URI
        let input = r#"<a href="data:text/html,<script>alert(1)</script>">click</a>"#;
        let output = filter.process(input);
        assert!(!output.contains("data:"));

        // javascript: URI
        let input = r#"<a href="javascript:alert(1)">click</a>"#;
        let output = filter.process(input);
        assert!(!output.contains("javascript:"));
    }

    #[test]
    fn filtered_html_img_attrs_preserved() {
        let filter = FilteredHtmlFilter;
        let input = r#"<img src="photo.jpg" alt="A photo" width="200" height="100">"#;
        let output = filter.process(input);
        assert!(output.contains(r#"src="photo.jpg""#));
        assert!(output.contains(r#"alt="A photo""#));
        assert!(output.contains(r#"width="200""#));
        assert!(output.contains(r#"height="100""#));
    }

    #[test]
    fn filtered_html_adds_link_rel() {
        let filter = FilteredHtmlFilter;
        let input = r#"<a href="https://example.com">Link</a>"#;
        let output = filter.process(input);
        assert!(output.contains("noopener"));
        assert!(output.contains("noreferrer"));
    }

    #[test]
    fn filtered_html_td_th_attrs() {
        let filter = FilteredHtmlFilter;
        let input =
            r#"<table><tr><td colspan="2">Cell</td><th rowspan="3">Header</th></tr></table>"#;
        let output = filter.process(input);
        assert!(output.contains(r#"colspan="2""#));
        assert!(output.contains(r#"rowspan="3""#));
    }

    // SECURITY REGRESSION TEST — Story 27.1 (XSS): ammonia strips <style> tags
    #[test]
    fn filtered_html_removes_style_tags() {
        let filter = FilteredHtmlFilter;
        let input = "<style>body { display:none }</style><p>Visible</p>";
        let output = filter.process(input);
        assert!(!output.contains("style"));
        assert!(output.contains("<p>Visible</p>"));
    }

    #[test]
    fn is_allowed_tag_case_insensitive() {
        assert!(FilteredHtmlFilter::is_allowed_tag("P"));
        assert!(FilteredHtmlFilter::is_allowed_tag("A"));
        assert!(!FilteredHtmlFilter::is_allowed_tag("SCRIPT"));
    }

    #[test]
    fn for_format_checked_downgrades_full_html() {
        let pipeline = FilterPipeline::for_format_checked("full_html", false);
        // Should downgrade: script tags should be stripped (filtered_html behavior)
        let input = "<script>alert('xss')</script><p>Safe</p>";
        let output = pipeline.process(input);
        assert!(!output.contains("script"));
        assert!(output.contains("<p>Safe</p>"));
    }

    // SECURITY REGRESSION TEST — B151: permitted full_html is still cleaned
    #[test]
    fn for_format_checked_allows_full_html_when_permitted() {
        let pipeline = FilterPipeline::for_format_checked("full_html", true);
        let input = r#"<p class="lead">Hi</p><script>alert('test')</script>"#;
        let output = pipeline.process(input);
        assert!(!output.contains("script"));
        assert!(output.contains(r#"<p class="lead">Hi</p>"#));
    }

    #[test]
    fn for_format_checked_plain_text_unaffected() {
        let pipeline = FilterPipeline::for_format_checked("plain_text", false);
        let input = "<b>bold</b>";
        let output = pipeline.process(input);
        assert!(output.contains("&lt;b&gt;"));
    }

    // SECURITY REGRESSION TEST — Story 27.1 Finding R2-1, updated for B151:
    // full_html is never raw — it is cleaned by TrustedHtmlFilter, not
    // downgraded to plain_text, but a script still never survives.
    #[test]
    fn for_format_rejects_script_in_full_html() {
        let pipeline = FilterPipeline::for_format("full_html");
        let input = r#"<p class="lead">Hi</p><script>alert('xss')</script>"#;
        let output = pipeline.process(input);
        assert!(!output.contains("<script"));
        assert!(output.contains(r#"<p class="lead">Hi</p>"#));
    }

    // SECURITY REGRESSION TEST — Story 27.1 Finding R2-1: plain_text allowed
    #[test]
    fn for_format_allows_plain_text() {
        let pipeline = FilterPipeline::for_format("plain_text");
        let input = "<b>bold</b>";
        let output = pipeline.process(input);
        assert!(output.contains("&lt;b&gt;"));
    }

    // SECURITY REGRESSION TEST — Story 27.1 Finding R2-1: filtered_html allowed
    #[test]
    fn for_format_allows_filtered_html() {
        let pipeline = FilterPipeline::for_format("filtered_html");
        let input = "<p>Hello</p><script>bad</script>";
        let output = pipeline.process(input);
        assert!(output.contains("<p>Hello</p>"));
        assert!(!output.contains("script"));
    }

    // SECURITY REGRESSION TEST — Story 27.1 Finding R2-1: unknown formats downgraded
    #[test]
    fn for_format_rejects_unknown() {
        let pipeline = FilterPipeline::for_format("evil_format");
        let input = "<b>bold</b>";
        let output = pipeline.process(input);
        assert!(output.contains("&lt;b&gt;"));
    }

    #[test]
    fn empty_pipeline_is_passthrough() {
        let pipeline = FilterPipeline::new();
        let input = "<script>alert('xss')</script>";
        let output = pipeline.process(input);
        assert_eq!(input, output);
    }

    #[test]
    fn pipeline_chains_filters_in_order() {
        // plain_text = HtmlEscape then Newline
        // HtmlEscape converts < to &lt;, then Newline converts \n to <br>\n
        let pipeline = FilterPipeline::plain_text();
        let input = "<b>bold</b>\nnext";
        let output = pipeline.process(input);
        // After escape: "&lt;b&gt;bold&lt;/b&gt;\nnext"
        // After newline: "&lt;b&gt;bold&lt;/b&gt;<br>\nnext"
        assert!(output.contains("&lt;b&gt;"));
        assert!(output.contains("<br>\n"));
    }

    #[test]
    fn url_filter_skips_urls_in_href() {
        let filter = UrlFilter;
        let input = r#"<a href="https://example.com">link</a>"#;
        let output = filter.process(input);
        // Should NOT double-wrap the URL since it's already in href
        assert!(!output.contains(r#"<a href="<a href="#));
        assert!(output.contains(r#"href="https://example.com""#));
    }

    #[test]
    fn url_filter_skips_urls_in_src() {
        let filter = UrlFilter;
        let input = r#"<img src="https://example.com/photo.jpg">"#;
        let output = filter.process(input);
        assert!(!output.contains(r#"<a href="https://example.com/photo.jpg""#));
    }

    #[test]
    fn filtered_html_preserves_table_structure() {
        let filter = FilteredHtmlFilter;
        let input = "<table><thead><tr><th>Header</th></tr></thead><tbody><tr><td>Cell</td></tr></tbody></table>";
        let output = filter.process(input);
        assert!(output.contains("<table>"));
        assert!(output.contains("<thead>"));
        assert!(output.contains("<tbody>"));
        assert!(output.contains("<tr>"));
        assert!(output.contains("<th>"));
        assert!(output.contains("<td>"));
    }

    #[test]
    fn filtered_html_preserves_text_formatting() {
        let filter = FilteredHtmlFilter;
        let input = "<p><strong>Bold</strong> and <em>italic</em> and <u>underline</u> and <s>strike</s></p>";
        let output = filter.process(input);
        assert!(output.contains("<strong>Bold</strong>"));
        assert!(output.contains("<em>italic</em>"));
        assert!(output.contains("<u>underline</u>"));
        assert!(output.contains("<s>strike</s>"));
    }

    #[test]
    fn filtered_html_preserves_headings() {
        let filter = FilteredHtmlFilter;
        for level in 1..=6 {
            let input = format!("<h{level}>Heading {level}</h{level}>");
            let output = filter.process(&input);
            assert!(
                output.contains(&format!("<h{level}>")),
                "h{level} not preserved"
            );
        }
    }

    #[test]
    fn for_format_routes_correctly() {
        // Verify each named format routes to the expected pipeline behavior
        let plain = FilterPipeline::for_format("plain_text");
        assert!(plain.process("<b>x</b>").contains("&lt;b&gt;"));

        let filtered = FilterPipeline::for_format("filtered_html");
        assert!(
            filtered
                .process("<p>ok</p><script>bad</script>")
                .contains("<p>ok</p>")
        );

        let full = FilterPipeline::for_format("full_html");
        let full_output = full.process(r#"<p class="lead">ok</p><script>bad</script>"#);
        assert!(full_output.contains(r#"<p class="lead">ok</p>"#));
        assert!(!full_output.contains("script"));
    }

    // -----------------------------------------------------------------------
    // TrustedHtmlFilter (B151): full_html is rich, never raw.
    // -----------------------------------------------------------------------

    // SECURITY REGRESSION TEST — B151: script element and its content removed
    #[test]
    fn trusted_html_removes_script() {
        let filter = TrustedHtmlFilter;
        let output = filter.process("<p>Safe</p><script>alert('xss')</script>");
        assert!(!output.contains("script"));
        assert!(!output.contains("alert"));
        assert!(output.contains("<p>Safe</p>"));
    }

    // SECURITY REGRESSION TEST — B151: style element and its content removed
    #[test]
    fn trusted_html_removes_style_element() {
        let filter = TrustedHtmlFilter;
        let output = filter.process("<style>body{display:none}</style><p>Visible</p>");
        assert!(!output.contains("style"));
        assert!(!output.contains("display"));
        assert!(output.contains("<p>Visible</p>"));
    }

    // B308: an allowlisted style declaration survives
    #[test]
    fn trusted_html_keeps_allowlisted_style() {
        let filter = TrustedHtmlFilter;
        let output = filter.process(r#"<p style="color:red">Text</p>"#);
        assert!(output.contains(r#"style="color:red""#), "{output}");
        assert!(output.contains("Text"));
    }

    // B308: multiple allowlisted declarations survive together
    #[test]
    fn trusted_html_keeps_multiple_allowlisted_style_declarations() {
        let filter = TrustedHtmlFilter;
        let output =
            filter.process(r#"<p style="color: red; text-align: center; width: 50%">Text</p>"#);
        assert!(output.contains("color:red"), "{output}");
        assert!(output.contains("text-align:center"), "{output}");
        assert!(output.contains("width:50%"), "{output}");
    }

    // B308: a style property not on the allowlist is dropped, the rest kept
    #[test]
    fn trusted_html_strips_non_allowlisted_style_properties() {
        let filter = TrustedHtmlFilter;
        for property in ["position", "behavior", "-moz-binding", "background-image"] {
            let input = format!(r#"<p style="color: red; {property}: evil">Text</p>"#);
            let output = filter.process(&input);
            assert!(!output.contains(property), "{property} survived: {output}");
            assert!(output.contains("color:red"), "{property}: {output}");
        }
    }

    // B308: a declaration whose value smuggles a URL, expression, javascript:
    // scheme, backslash escape or comment is dropped even on an allowlisted
    // property
    #[test]
    fn trusted_html_strips_dangerous_style_values() {
        let filter = TrustedHtmlFilter;
        for value in [
            "color: url(evil.css)",
            "width: expression(alert(1))",
            "color: javascript:alert(1)",
            r"width: 1\65 x",
            "color: red/*comment*/",
        ] {
            let input = format!(r#"<p style="{value}">Text</p>"#);
            let output = filter.process(&input);
            assert!(
                !output.contains("url(")
                    && !output.contains("expression(")
                    && !output.contains("javascript:"),
                "{value} survived: {output}"
            );
            assert!(output.contains("Text"));
        }
    }

    #[test]
    fn strip_dangerous_style_values_keeps_safe_declarations() {
        let output = strip_dangerous_style_values("color: red; text-align: center");
        assert_eq!(output, "color: red; text-align: center");
    }

    #[test]
    fn strip_dangerous_style_values_drops_only_the_bad_declaration() {
        let output = strip_dangerous_style_values("color: red; width: expression(alert(1))");
        assert_eq!(output, "color: red");
    }

    #[test]
    fn strip_dangerous_style_values_case_insensitive() {
        let output = strip_dangerous_style_values("color: JAVASCRIPT:alert(1)");
        assert_eq!(output, "");
    }

    // B308: legacy presentational tags and attributes survive full_html
    #[test]
    fn trusted_html_keeps_legacy_presentational_markup() {
        let filter = TrustedHtmlFilter;

        let font = filter.process(r#"<font color="red" face="Arial" size="4">Q:</font>"#);
        assert!(font.contains(r#"color="red""#));
        assert!(font.contains(r#"face="Arial""#));
        assert!(font.contains(r#"size="4""#));

        let anchor = filter.process(r#"<a name="section1">Jump</a>"#);
        assert!(anchor.contains(r#"name="section1""#));

        let img =
            filter.process(r#"<img src="/a.png" border="1" hspace="5" vspace="5" align="left">"#);
        assert!(img.contains(r#"border="1""#));
        assert!(img.contains(r#"hspace="5""#));
        assert!(img.contains(r#"vspace="5""#));
        assert!(img.contains(r#"align="left""#));

        let table = filter.process(
            r#"<table border="1" cellpadding="2" cellspacing="3" width="100%" align="center" bgcolor="white"><tr><th valign="middle" width="30" height="15" bgcolor="gray" nowrap>Head</th><td align="left" valign="top" width="50" height="20" bgcolor="silver" nowrap style="color: red; text-align: center">Cell</td></tr></table>"#,
        );
        assert!(table.contains(r#"border="1""#));
        assert!(table.contains(r#"cellpadding="2""#));
        assert!(table.contains(r#"cellspacing="3""#));
        assert!(table.contains(r#"width="100%""#));
        assert!(table.contains(r#"align="center""#));
        assert!(table.contains(r#"bgcolor="white""#));
        assert!(table.contains(r#"valign="middle""#), "th valign: {table}");
        assert!(table.contains(r#"width="30""#), "th width: {table}");
        assert!(table.contains(r#"height="15""#), "th height: {table}");
        assert!(table.contains(r#"bgcolor="gray""#), "th bgcolor: {table}");
        assert!(table.contains(r#"valign="top""#), "td valign: {table}");
        assert!(table.contains(r#"width="50""#), "td width: {table}");
        assert!(table.contains(r#"height="20""#), "td height: {table}");
        assert!(table.contains(r#"bgcolor="silver""#), "td bgcolor: {table}");
        assert!(table.contains("nowrap"));
        assert!(table.contains("color:red"));
        assert!(table.contains("text-align:center"));
    }

    // CSS property names are case-insensitive: an uppercase one is kept
    #[test]
    fn trusted_html_keeps_a_property_written_in_capitals() {
        let filter = TrustedHtmlFilter;
        let output = filter.process(r#"<p style="COLOR: red; Text-Align: center">Text</p>"#);
        assert!(output.contains("color:red"), "{output}");
        assert!(output.contains("text-align:center"), "{output}");
        let output = filter.process(r#"<p style="POSITION: fixed; Width: URL(x)">Text</p>"#);
        assert!(!output.contains("position"), "{output}");
        assert!(!output.contains("url"), "{output}");
    }

    // B308: an empty style attribute is harmless and does not panic
    #[test]
    fn trusted_html_keeps_empty_style_attribute() {
        let filter = TrustedHtmlFilter;
        let output = filter.process(r#"<p style="">Text</p>"#);
        assert!(output.contains("Text"));
    }

    // B308: a declaration with only whitespace between `url` and `(` is still
    // caught by the value backstop, not just an exact `url(` substring
    #[test]
    fn strip_dangerous_style_values_catches_whitespace_obfuscation() {
        let output = strip_dangerous_style_values("color: url (evil.png)");
        assert_eq!(output, "");
        let output = strip_dangerous_style_values("color: javascript : alert(1)");
        assert_eq!(output, "");
    }

    // SECURITY REGRESSION TEST — B151: every on* handler is stripped
    #[test]
    fn trusted_html_removes_event_handlers() {
        let filter = TrustedHtmlFilter;
        for (tag_html, handler) in [
            (r#"<div onclick="x()">click</div>"#, "onclick"),
            (r#"<img src="/a.png" onerror="x()">"#, "onerror"),
            (r#"<body onload="x()">hi</body>"#, "onload"),
            (r#"<input onfocus="x()">"#, "onfocus"),
            (r#"<a href="/" onmouseover="x()">link</a>"#, "onmouseover"),
        ] {
            let output = filter.process(tag_html);
            assert!(!output.contains(handler), "{handler} survived: {output}");
        }
    }

    // SECURITY REGRESSION TEST — B151: javascript: and data: URLs are blocked
    #[test]
    fn trusted_html_removes_javascript_and_data_urls() {
        let filter = TrustedHtmlFilter;
        let js = filter.process(r#"<a href="javascript:alert(1)">click</a>"#);
        assert!(!js.contains("javascript:"));

        let data =
            filter.process(r#"<a href="data:text/html,<script>alert(1)</script>">click</a>"#);
        assert!(!data.contains("data:"));
    }

    // SECURITY REGRESSION TEST — B151: SVG with onload is neutralised
    #[test]
    fn trusted_html_removes_svg_onload() {
        let filter = TrustedHtmlFilter;
        let output = filter.process(r#"<svg onload="alert(1)"><circle r="50"/></svg>"#);
        assert!(!output.contains("onload"));
        assert!(!output.contains("alert"));
    }

    // SECURITY REGRESSION TEST — B151: iframe is not in the trusted allowlist
    #[test]
    fn trusted_html_removes_iframe() {
        let filter = TrustedHtmlFilter;
        let output = filter.process("<p>Keep</p><iframe src=\"https://evil.example\"></iframe>");
        assert!(output.contains("<p>Keep</p>"));
        assert!(!output.contains("iframe"));
    }

    // B343: a plain GET search form survives full_html intact.
    #[test]
    fn trusted_html_keeps_a_plain_get_search_form() {
        let filter = TrustedHtmlFilter;
        let input = r#"<form action="/search" method="get"><label for="edit-keys">Search</label><input type="text" name="keys" id="edit-keys"><button type="submit">Search</button></form>"#;
        let output = filter.process(input);
        assert!(output.contains(r#"action="/search""#), "{output}");
        assert!(output.contains(r#"method="get""#), "{output}");
        assert!(
            output.contains("<label for=\"edit-keys\">Search</label>"),
            "{output}"
        );
        assert!(
            output.contains(r#"<input type="text" name="keys" id="edit-keys">"#),
            "{output}"
        );
        assert!(
            output.contains(r#"<button type="submit">Search</button>"#),
            "{output}"
        );
    }

    // B343c: a form whose method is anything but GET is made inert with
    // `method="dialog"`, which outside a `<dialog>` submits nothing. Dropping
    // the method would make it a GET form and put values meant for a request
    // body into a URL. A GET form keeps `get`, however it is written.
    #[test]
    fn trusted_html_makes_a_non_get_form_inert() {
        let filter = TrustedHtmlFilter;
        for method in ["post", "POST", " post ", "put", "dialog", ""] {
            let output = filter.process(&format!(
                r#"<form action="/search" method="{method}"><input type="text" name="keys"></form>"#
            ));
            assert!(
                output.contains(r#"<form action="/search" method="dialog">"#),
                "{method:?}: {output}"
            );
        }
        for method in ["get", "GET", " Get "] {
            let output = filter.process(&format!(
                r#"<form action="/search" method="{method}"></form>"#
            ));
            assert!(output.contains(r#"method="get""#), "{method:?}: {output}");
        }
        // A form with no method is a GET form already, and stays one.
        let output = filter.process(r#"<form action="/search"></form>"#);
        assert_eq!(output, r#"<form action="/search"></form>"#);
    }

    // B343: an off-site action is dropped. These run with no site origin
    // recorded, so even an absolute URL could not be this site's own; the
    // same-origin case is `site_action_keeps_the_sites_own_origin_as_a_path`.
    //
    // The tab, carriage return and line feed cases are a browser removes
    // exactly those three characters from a URL wherever they occur, not only
    // at its ends, before resolving it: the same trick a `javascript:` filter
    // that only checks the written value is smuggled past. An action that
    // only looks site-relative once a browser has done that strip (`/\t/evil.example`
    // collapses to the protocol-relative `//evil.example`) must still be
    // refused.
    #[test]
    fn trusted_html_strips_an_off_site_form_action() {
        let filter = TrustedHtmlFilter;
        for action in [
            "https://evil.example/search",
            "http://evil.example/search",
            "//evil.example/search",
            "javascript:alert(1)",
            "/\t/evil.example/search",
            "/\r\\evil.example/search",
            "/\n/evil.example/search",
        ] {
            let output = filter.process(&format!(
                r#"<form action="{action}"><input type="text" name="q"></form>"#
            ));
            assert!(!output.contains("evil.example"), "{action:?}: {output}");
            assert!(!output.contains("javascript:"), "{action:?}: {output}");
        }
    }

    // B343: `site_relative_action` strips a tab, CR or LF before judging the
    // value, rather than trusting a check against the raw string, and the
    // string it returns (what gets written to the page) has them removed too.
    #[test]
    fn site_relative_action_strips_interior_control_characters_before_checking() {
        assert_eq!(site_relative_action("/search"), Some("/search".to_string()));
        assert_eq!(site_relative_action("/\t/evil.example"), None);
        assert_eq!(site_relative_action("/\r\\evil.example"), None);
        assert_eq!(site_relative_action("/\n/evil.example"), None);
        // A tab elsewhere in an otherwise site-relative path does not make it
        // unsafe on its own; it is removed, not merely a disqualifier.
        assert_eq!(
            site_relative_action("/search\t?q=1"),
            Some("/search?q=1".to_string())
        );
    }

    // B343c: an absolute action on the site's own origin is written out as
    // the site path it names; any other origin, scheme or shape is dropped.
    #[test]
    fn site_action_keeps_the_sites_own_origin_as_a_path() {
        let site = url::Url::parse("https://www.example.org").unwrap().origin();
        let site = Some(&site);
        assert_eq!(
            site_action("https://www.example.org/search?q=1#top", site),
            Some("/search?q=1#top".to_string())
        );
        assert_eq!(
            site_action("HTTPS://WWW.EXAMPLE.ORG:443/search", site),
            Some("/search".to_string())
        );
        assert_eq!(
            site_action("https://www.example.org", site),
            Some("/".to_string())
        );
        assert_eq!(
            site_action("https://www.example.org/\tsearch", site),
            Some("/search".to_string())
        );
        for other in [
            "http://www.example.org/search",
            "https://www.example.org:8443/search",
            "https://example.org/search",
            "https://www.example.org.evil.example/search",
            "https://evil.example/search",
            "//www.example.org/search",
            "/\\www.example.org/search",
            "https://www.example.org//evil.example/search",
            "https://www.example.org/\t/evil.example/search",
            "javascript:alert(1)",
            "data:text/html,x",
            "./search",
            "search",
            "?q=1",
            "",
        ] {
            assert_eq!(site_action(other, site), None, "{other:?}");
        }
    }

    // B343c: with no site origin recorded, only a site path is kept.
    #[test]
    fn site_action_without_an_origin_keeps_only_a_site_path() {
        assert_eq!(site_action("/search", None), Some("/search".to_string()));
        assert_eq!(site_action("https://www.example.org/search", None), None);
    }

    // B343c: aria-labelledby and aria-describedby are kept on a form, its
    // input and its button only when they hold element ids.
    #[test]
    fn trusted_html_keeps_aria_references_that_are_ids() {
        let filter = TrustedHtmlFilter;
        let output = filter.process(
            r#"<form action="/search" aria-labelledby="head" aria-describedby="help more"><input type="search" name="q" aria-labelledby="head" aria-describedby="help"><button type="submit" aria-labelledby="go">Go</button></form>"#,
        );
        assert!(
            output.contains(
                r#"<form action="/search" aria-labelledby="head" aria-describedby="help more">"#
            ),
            "{output}"
        );
        assert!(
            output.contains(
                r#"<input type="search" name="q" aria-labelledby="head" aria-describedby="help">"#
            ),
            "{output}"
        );
        assert!(
            output.contains(r#"<button type="submit" aria-labelledby="go">"#),
            "{output}"
        );
        for bad in ["", "  ", "a<b", "x\"y", "javascript:alert(1)", "a,b", "a/b"] {
            let escaped = bad.replace('"', "&quot;").replace('<', "&lt;");
            let output =
                filter.process(&format!(r#"<input name="q" aria-describedby="{escaped}">"#));
            assert!(!output.contains("aria-describedby"), "{bad:?}: {output}");
        }
        // Not added to any other tag.
        let output = filter.process(r#"<div aria-describedby="help">x</div>"#);
        assert!(!output.contains("aria-describedby"), "{output}");
    }

    // B343: an event handler on a form or its fields is removed like anywhere
    // else in full_html.
    #[test]
    fn trusted_html_strips_an_event_handler_from_a_form() {
        let filter = TrustedHtmlFilter;
        let output = filter.process(
            r#"<form action="/search" onsubmit="evil()"><input type="text" name="q" onfocus="evil()"></form>"#,
        );
        assert!(!output.contains("onsubmit"), "{output}");
        assert!(!output.contains("onfocus"), "{output}");
        assert!(!output.contains("evil"), "{output}");
    }

    // B343: an input whose type is not on the allowed list loses its type
    // (the browser then treats it as a plain text box) rather than keeping a
    // password, file picker or hidden field a pasted body should not get.
    #[test]
    fn trusted_html_strips_a_disallowed_input_type() {
        let filter = TrustedHtmlFilter;
        for bad_type in ["password", "file", "hidden"] {
            let output = filter.process(&format!(r#"<input type="{bad_type}" name="q">"#));
            assert!(!output.contains(bad_type), "{bad_type}: {output}");
        }
    }

    // An unclosed tag does not panic and does not leak the rest of the
    // document as unescaped text.
    #[test]
    fn trusted_html_handles_unclosed_tag() {
        let filter = TrustedHtmlFilter;
        let output = filter.process("<p>Unclosed<script>alert(1)");
        assert!(!output.contains("script"));
        assert!(!output.contains("alert"));
    }

    #[test]
    fn trusted_html_preserves_rich_markup() {
        let filter = TrustedHtmlFilter;
        let input = r#"<div class="article" id="main"><h2>Title</h2><figure><img src="/a.png" alt="A"></figure><table><tr><td>Cell</td></tr></table><span class="tag">x</span></div>"#;
        let output = filter.process(input);
        assert!(output.contains(r#"<div class="article" id="main">"#));
        assert!(output.contains("<h2>Title</h2>"));
        assert!(output.contains("<figure>"));
        assert!(output.contains(r#"<img src="/a.png" alt="A">"#) || output.contains("<img"));
        assert!(output.contains("<table>"));
        assert!(output.contains(r#"<span class="tag">x</span>"#));
    }

    #[test]
    fn trusted_html_adds_link_rel_and_keeps_target() {
        let filter = TrustedHtmlFilter;
        let output = filter.process(r#"<a href="https://example.com" target="_blank">Link</a>"#);
        assert!(output.contains("noopener"));
        assert!(output.contains("noreferrer"));
        assert!(output.contains(r#"target="_blank""#));
    }

    #[test]
    fn trusted_html_name() {
        assert_eq!(TrustedHtmlFilter.name(), "trusted_html");
    }
}

#[cfg(test)]
pub(crate) mod sanitizer_probe {
    /// Tags probed: ammonia's defaults and the extras any policy adds or must refuse.
    pub(crate) const PROBE_TAGS: &[&str] = &[
        "a",
        "abbr",
        "acronym",
        "area",
        "article",
        "aside",
        "audio",
        "b",
        "bdi",
        "bdo",
        "blockquote",
        "br",
        "button",
        "caption",
        "center",
        "cite",
        "code",
        "col",
        "colgroup",
        "data",
        "dd",
        "del",
        "details",
        "dfn",
        "div",
        "dl",
        "dt",
        "em",
        "embed",
        "fieldset",
        "figcaption",
        "figure",
        "font",
        "footer",
        "form",
        "h1",
        "h2",
        "h3",
        "h4",
        "h5",
        "h6",
        "header",
        "hgroup",
        "hr",
        "i",
        "iframe",
        "img",
        "input",
        "ins",
        "kbd",
        "label",
        "li",
        "map",
        "mark",
        "nav",
        "object",
        "ol",
        "p",
        "picture",
        "pre",
        "q",
        "rp",
        "rt",
        "rtc",
        "ruby",
        "s",
        "samp",
        "script",
        "section",
        "select",
        "small",
        "source",
        "span",
        "strike",
        "strong",
        "style",
        "sub",
        "summary",
        "sup",
        "svg",
        "table",
        "tbody",
        "td",
        "textarea",
        "tfoot",
        "th",
        "thead",
        "time",
        "tr",
        "tt",
        "u",
        "ul",
        "var",
        "video",
        "wbr",
    ];
    /// Attributes probed on every tag.
    pub(crate) const PROBE_ATTRS: &[(&str, &str)] = &[
        ("action", "/f"),
        ("align", "left"),
        ("allow", "autoplay"),
        ("allowfullscreen", ""),
        ("alt", "a"),
        ("aria-label", "a"),
        ("aria-describedby", "d"),
        ("aria-labelledby", "l"),
        ("bgcolor", "red"),
        ("border", "1"),
        ("cellpadding", "1"),
        ("cellspacing", "1"),
        ("checked", ""),
        ("cite", "/c"),
        ("class", "c language-rust align-left footnote-reference"),
        ("color", "red"),
        ("colspan", "2"),
        ("face", "x"),
        ("for", "f"),
        ("frameborder", "0"),
        ("height", "1"),
        ("href", "/x"),
        ("hspace", "1"),
        ("id", "fn-1"),
        ("lang", "en"),
        ("loading", "lazy"),
        ("method", "post"),
        ("name", "n"),
        ("nowrap", ""),
        ("onclick", "x()"),
        ("role", "note"),
        ("rowspan", "2"),
        ("size", "2"),
        ("src", "/y.png"),
        ("style", "color: red"),
        ("target", "_blank"),
        ("title", "t"),
        ("type", "checkbox"),
        ("valign", "top"),
        ("vspace", "1"),
        ("width", "1"),
    ];

    /// What `clean` keeps of every probe tag carrying every probe attribute:
    /// one line per kept tag, `tag: attr attr …` (attributes as written out,
    /// sorted). A tag it removes has no line.
    pub(crate) fn fingerprint(clean: impl Fn(&str) -> String) -> String {
        let attrs: String = PROBE_ATTRS
            .iter()
            .map(|(name, value)| format!(" {name}=\"{value}\""))
            .collect();
        let mut lines = Vec::new();
        for tag in PROBE_TAGS {
            let element = format!("<{tag}{attrs}>x</{tag}>");
            // A table part parses as one only inside a table.
            let probe = match *tag {
                "td" | "th" => format!("<table><tbody><tr>{element}</tr></tbody></table>"),
                "tr" => format!("<table><tbody>{element}</tbody></table>"),
                "thead" | "tbody" | "tfoot" | "caption" | "colgroup" => {
                    format!("<table>{element}</table>")
                }
                "col" => format!("<table><colgroup><col{attrs}></colgroup></table>"),
                "li" => format!("<ul>{element}</ul>"),
                "dd" | "dt" => format!("<dl>{element}</dl>"),
                _ => element,
            };
            let out = clean(&probe);
            let open = format!("<{tag}");
            let Some(start) = out.find(&open) else {
                continue;
            };
            let rest = &out[start + open.len()..];
            if !(rest.starts_with(' ') || rest.starts_with('>') || rest.starts_with('/')) {
                continue;
            }
            let end = rest.find('>').unwrap_or(rest.len());
            let mut kept: Vec<String> = Vec::new();
            let mut s = &rest[..end];
            while let Some(eq_or_space) = s.trim_start().chars().next() {
                let _ = eq_or_space;
                s = s.trim_start();
                let name_end = s.find(['=', ' ', '/']).unwrap_or(s.len());
                let name = &s[..name_end];
                if name.is_empty() {
                    break;
                }
                let mut after = &s[name_end..];
                let mut value = String::new();
                if let Some(v) = after.strip_prefix("=\"") {
                    let close = v.find('"').unwrap_or(v.len());
                    value = v[..close].to_string();
                    after = &v[(close + 1).min(v.len())..];
                }
                kept.push(
                    if name == "class"
                        || name == "style"
                        || name == "rel"
                        || name == "id"
                        || name == "type"
                        || name == "method"
                    {
                        format!("{name}={value}")
                    } else {
                        name.to_string()
                    },
                );
                s = after;
            }
            kept.sort();
            lines.push(format!("{tag}: {}", kept.join(" ")));
        }
        lines.join("\n")
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod policy_tests {
    use super::sanitizer_probe::fingerprint;
    use super::*;

    /// What each caller kept before B85b, by caller.
    fn recorded(caller: &str) -> String {
        let fixture = include_str!("sanitizer_policies.txt");
        let start = fixture
            .find(&format!("=== {caller}\n"))
            .unwrap_or_else(|| panic!("no section for {caller}"));
        let body = &fixture[start + caller.len() + 5..];
        let end = body.find("=== ").unwrap_or(body.len());
        body[..end].trim_end().to_string()
    }

    /// **B85b.** Folding the sanitizers onto named policies changed no
    /// caller's allowlist: every tag and attribute each kept, it keeps.
    #[test]
    fn every_caller_keeps_what_it_kept() {
        let callers: [(&str, String); 9] = [
            (
                "filtered_html",
                fingerprint(|s| FilteredHtmlFilter.process(s)),
            ),
            (
                "trusted_html",
                fingerprint(|s| TrustedHtmlFilter.process(s)),
            ),
            (
                "page_builder",
                fingerprint(|s| FilterPipeline::sanitize(Policy::PageBuilder, s)),
            ),
            (
                "markdown",
                fingerprint(|s| FilterPipeline::sanitize(Policy::Markdown, s)),
            ),
            (
                "block_render",
                fingerprint(|s| FilterPipeline::sanitize(Policy::Basic, s)),
            ),
            (
                "block_types",
                fingerprint(crate::content::block_types::sanitize_html),
            ),
            ("strip_html", fingerprint(strip_html)),
            ("ai_chat", fingerprint(strip_html)),
            (
                "display",
                fingerprint(|s| FilterPipeline::sanitize(Policy::Display, s)),
            ),
        ];
        for (caller, now) in callers {
            assert_eq!(now, recorded(caller), "{caller} keeps something different");
        }
    }

    /// **B539.** A page builder component's ids keep their meaning: every
    /// `id` is prefixed, and the references to one are rewritten to match.
    #[test]
    fn page_builder_ids_are_prefixed_and_references_follow() {
        let html = r##"<details id="item-1"><summary id="sum-1" aria-controls="panel-1" aria-expanded="false">Q</summary><div id="panel-1" role="region" aria-labelledby="sum-1" aria-describedby="sum-1 panel-1">A</div></details><nav><a href="#intro">Intro</a><a href="#pb-already">x</a><a href="#">top</a></nav><h2 id="intro">Intro</h2>"##;
        let out = FilterPipeline::sanitize(Policy::PageBuilder, html);
        assert!(out.contains(r#"id="pb-item-1""#), "{out}");
        assert!(out.contains(r#"id="pb-sum-1""#), "{out}");
        assert!(out.contains(r#"aria-controls="pb-panel-1""#), "{out}");
        assert!(out.contains(r#"aria-expanded="false""#), "{out}");
        assert!(out.contains(r#"id="pb-panel-1""#), "{out}");
        assert!(out.contains(r#"aria-labelledby="pb-sum-1""#), "{out}");
        assert!(
            out.contains(r#"aria-describedby="pb-sum-1 pb-panel-1""#),
            "{out}"
        );
        // A table of contents link resolves to a heading id in the same output.
        assert!(out.contains(r##"href="#pb-intro""##), "{out}");
        assert!(out.contains(r#"<h2 id="pb-intro">"#), "{out}");
        assert!(out.contains(r##"href="#pb-already""##), "{out}");
        assert!(out.contains(r##"href="#""##), "{out}");
        // Sanitizing twice changes nothing.
        assert_eq!(FilterPipeline::sanitize(Policy::PageBuilder, &out), out);
    }

    /// **B539.** The page builder policy still removes everything that runs
    /// or styles, and a component cannot claim an id outside the prefix.
    #[test]
    fn page_builder_still_strips_scripts_styles_and_handlers() {
        let html = r#"<div id="x" style="color:red" onclick="alert(1)" onfocus="a()"><script>alert(1)</script><a href="javascript:alert(1)" id="y">l</a><p style="x:y">t</p></div>"#;
        let out = FilterPipeline::sanitize(Policy::PageBuilder, html);
        for banned in ["<script", "style=", "onclick", "onfocus", "javascript:"] {
            assert!(!out.contains(banned), "{banned} in {out}");
        }
        assert!(out.contains(r#"id="pb-x""#), "{out}");
        assert!(!out.contains(r#" id="x""#), "{out}");
        assert!(!out.contains(r#" id="y""#), "{out}");
    }

    /// The policies themselves: none keeps a script, a handler or a
    /// `javascript:` link.
    #[test]
    fn no_policy_keeps_a_script_a_handler_or_a_javascript_link() {
        let input =
            r#"<p onclick="x()">a<script>alert(1)</script><a href="javascript:alert(1)">b</a></p>"#;
        for policy in [
            Policy::Basic,
            Policy::FilteredHtml,
            Policy::TrustedHtml,
            Policy::PageBuilder,
            Policy::Markdown,
            Policy::Display,
        ] {
            let out = FilterPipeline::sanitize(policy, input);
            assert!(!out.contains("script"), "{policy:?}: {out}");
            assert!(!out.contains("onclick"), "{policy:?}: {out}");
            assert!(!out.contains("javascript"), "{policy:?}: {out}");
            assert!(out.contains('a') && out.contains('b'), "{policy:?}: {out}");
        }
        assert_eq!(strip_html(input), "ab");
    }

    // SECURITY REGRESSION TEST: RUSTSEC-2026-0716 (XSS). ammonia before 4.2.7
    // took MathML's `<set href>` for the SVG animation tag of the same name
    // and never checked the address. No fixed policy allows `math` or `set`,
    // but a stored format may list any tag but `script` and `style`, so the
    // format that allows exactly what the attack needs is cleaned here too.
    #[test]
    fn no_policy_keeps_a_javascript_link_on_a_mathml_set() {
        // The advisory's payload, then the same with a handler and a script.
        let payloads = [
            r#"
        <math xmlns="http://www.w3.org/1998/Math/MathML">
            <set href="javascript:alert(1)"><mi>x</mi></set>
        </math>
    "#,
            r#"<math><set href="JavaScript:alert(1)" onclick="alert(1)"><mi>x</mi></set><script>alert(1)</script></math>"#,
        ];
        let tags = ["math", "mi", "set"].map(String::from);
        let attributes = [("set".to_string(), vec!["href".to_string()])].into();
        let configured = ConfiguredHtmlFilter::new(&tags, &attributes);
        // The format does keep the element and a web address on it, so what is
        // missing below was removed for its scheme.
        let safe = r#"<math><set href="https://example.com/"><mi>x</mi></set></math>"#;
        assert_eq!(configured.process(safe), safe);

        for payload in payloads {
            let mut cleaned: Vec<(String, String)> = [
                Policy::Basic,
                Policy::FilteredHtml,
                Policy::TrustedHtml,
                Policy::PageBuilder,
                Policy::Markdown,
                Policy::Display,
            ]
            .into_iter()
            .map(|policy| {
                let out = FilterPipeline::sanitize(policy, payload);
                (format!("{policy:?}"), out)
            })
            .collect();
            cleaned.push(("strip_html".to_string(), strip_html(payload)));
            cleaned.push(("configured".to_string(), configured.process(payload)));
            for (name, out) in cleaned {
                let lower = out.to_ascii_lowercase();
                for banned in ["<script", "onclick", "javascript:", "alert("] {
                    assert!(!lower.contains(banned), "{name} keeps {banned}: {out}");
                }
            }
        }
    }

    // SECURITY REGRESSION TEST: RUSTSEC-2026-0756 (denial of service). ammonia
    // before 4.2.9 panicked on CSS nested past its parser's limit, wherever
    // `style` is kept with `filter_style_properties`: here, `full_html` and every
    // other format of its kind. The property has to be one the policy keeps, or
    // its value is never parsed.
    #[test]
    fn no_policy_panics_on_deeply_nested_css() {
        // 4.2.7 panicked from 76 levels down.
        let nested = |depth: usize| {
            format!(
                r#"<p style="color: red; width: {}1px{}">text</p>"#,
                "calc(".repeat(depth),
                ")".repeat(depth)
            )
        };

        type Clean = Box<dyn Fn(&str) -> String>;
        let mut cleaners: Vec<(String, Clean)> = [
            Policy::Basic,
            Policy::FilteredHtml,
            Policy::TrustedHtml,
            Policy::PageBuilder,
            Policy::Markdown,
            Policy::Display,
            Policy::Spread,
        ]
        .into_iter()
        .map(|policy| {
            let clean: Clean = Box::new(move |s: &str| FilterPipeline::sanitize(policy, s));
            (format!("{policy:?}"), clean)
        })
        .collect();
        // Each built-in format as an item's text goes through it, and a format
        // of the network's own with the trusted filter, which cleans as
        // `full_html` does whatever it is named.
        let mut formats = super::super::text_format::built_in();
        let own = super::super::text_format::TextFormat {
            format: "legacy_html".to_string(),
            name: "Legacy HTML".to_string(),
            ..formats
                .iter()
                .find(|f| f.format == "full_html")
                .unwrap()
                .clone()
        };
        let own_pipeline = own.pipeline();
        formats.push(own);
        for format in formats {
            let pipeline = format.pipeline();
            cleaners.push((
                format!("format {}", format.format),
                Box::new(move |s: &str| pipeline.process(s)),
            ));
        }
        // A stored format that asks for `style`, which is never kept.
        let configured = ConfiguredHtmlFilter::new(
            &["p".to_string()],
            &[("p".to_string(), vec!["style".to_string()])].into(),
        );
        cleaners.push((
            "configured".to_string(),
            Box::new(move |s: &str| configured.process(s)),
        ));
        cleaners.push(("strip_html".to_string(), Box::new(strip_html)));
        cleaners.push((
            "block_types".to_string(),
            Box::new(crate::content::block_types::sanitize_html),
        ));
        cleaners.push((
            "plugin form markup".to_string(),
            Box::new(|s: &str| {
                let mut html = s.to_string();
                crate::form::clean_markup(&mut html);
                html
            }),
        ));
        // ammonia itself, so the payload is known to reach the flaw.
        cleaners.push((
            "ammonia".to_string(),
            Box::new(|s: &str| {
                let mut builder = ammonia::Builder::default();
                builder
                    .add_generic_attributes(["style"])
                    .filter_style_properties(["width"].into());
                builder.clean(s).to_string()
            }),
        ));

        // Every cleaner runs before the verdict, so a failure names them all.
        let mut panicked = Vec::new();
        for (name, clean) in &cleaners {
            for depth in [100, 1000] {
                let html = nested(depth);
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| clean(&html))) {
                    Ok(out) => assert!(out.contains("text"), "{name} lost the text: {out}"),
                    Err(_) => panicked.push(format!("{name} at {depth}")),
                }
            }
        }
        assert!(panicked.is_empty(), "panicked: {panicked:?}");

        // Both do parse this property: a shallow value is kept.
        for shallow in [
            FilterPipeline::sanitize(Policy::TrustedHtml, &nested(2)),
            own_pipeline.process(&nested(2)),
        ] {
            assert!(shallow.contains("width:calc(calc(1px))"), "{shallow}");
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod attribute_value_tests {
    use super::super::text_format;
    use super::*;

    /// Both ways `filtered_html` renders: the code policy and the seeded row.
    fn filtered_html(input: &str) -> [String; 2] {
        let seeded = text_format::built_in()
            .into_iter()
            .find(|f| f.format == "filtered_html")
            .unwrap();
        [
            FilterPipeline::sanitize(Policy::FilteredHtml, input),
            ConfiguredHtmlFilter::new(&seeded.allowed_tags, &seeded.allowed_attributes)
                .process(input),
        ]
    }

    #[test]
    fn filtered_html_keeps_exactly_the_declared_classes() {
        let cases = [
            (
                r#"<pre><code class="hljs language-rust"><span class="hljs-keyword">fn</span></code></pre>"#,
                r#"<pre><code class="hljs language-rust"><span class="hljs-keyword">fn</span></code></pre>"#,
            ),
            (
                r#"<code class="language-rust evil">x</code>"#,
                r#"<code class="language-rust">x</code>"#,
            ),
            (r#"<span class="evil">x</span>"#, "<span>x</span>"),
            (r#"<code class="language-">x</code>"#, "<code>x</code>"),
            (r#"<div class="overlay">x</div>"#, "<div>x</div>"),
            (r#"<p class="lead">x</p>"#, "<p>x</p>"),
            (
                r#"<pre class="language-c evil">x</pre>"#,
                r#"<pre class="language-c">x</pre>"#,
            ),
            (
                r#"<span style="color:red" onclick="x()">x</span><script>y</script>"#,
                "<span>x</span>",
            ),
            ("<div>a</div><span>b</span>", "<div>a</div><span>b</span>"),
        ];
        for (input, expected) in cases {
            for got in filtered_html(input) {
                assert_eq!(got, expected, "{input}");
            }
        }
    }

    #[test]
    fn a_declared_value_list_applies_to_a_non_class_attribute_as_a_whole() {
        let tags = vec!["a".to_string()];
        let attrs = text_format::parse_attributes(r#"a: href target="_blank""#).unwrap();
        let filter = ConfiguredHtmlFilter::new(&tags, &attrs);
        let blank = filter.process(r#"<a href="https://e.com" target="_blank">x</a>"#);
        assert!(blank.contains(r#"target="_blank""#), "{blank}");
        let top = filter.process(r#"<a href="https://e.com" target="_top">x</a>"#);
        assert!(!top.contains("target"), "{top}");
    }

    #[test]
    fn a_wildcard_needs_a_character_after_the_prefix() {
        let tags = vec!["code".to_string()];
        let attrs = text_format::parse_attributes(r#"code: class="language-*""#).unwrap();
        let filter = ConfiguredHtmlFilter::new(&tags, &attrs);
        assert_eq!(
            filter.process(r#"<code class="language-r language- language">x</code>"#),
            r#"<code class="language-r">x</code>"#
        );
    }

    #[test]
    fn a_bare_class_keeps_any_class_as_before() {
        let tags = vec!["p".to_string(), "span".to_string(), "code".to_string()];
        let attrs = text_format::parse_attributes("p: class\nspan: class\ncode: class").unwrap();
        assert_eq!(
            ConfiguredHtmlFilter::new(&tags, &attrs).process(
                r#"<p class="lead x-1">a</p><span class="anything">b</span><code class="hljs evil">c</code>"#
            ),
            r#"<p class="lead x-1">a</p><span class="anything">b</span><code class="hljs evil">c</code>"#
        );
    }

    #[test]
    fn a_declaration_that_does_not_parse_is_dropped_not_panicked_on() {
        let tags = vec!["code".to_string()];
        let attrs = std::collections::BTreeMap::from([(
            "code".to_string(),
            vec![r#"class="""#.to_string(), r#"class="a"#.to_string()],
        )]);
        assert_eq!(
            ConfiguredHtmlFilter::new(&tags, &attrs).process(r#"<code class="a">x</code>"#),
            "<code>x</code>"
        );
    }

    #[test]
    fn stored_declarations_for_style_and_event_handlers_are_never_kept() {
        let tags = vec!["span".to_string()];
        let attrs = std::collections::BTreeMap::from([(
            "span".to_string(),
            vec![
                r#"onclick="x()""#.to_string(),
                r#"style="color:red""#.to_string(),
                "onmouseover".to_string(),
            ],
        )]);
        assert_eq!(
            ConfiguredHtmlFilter::new(&tags, &attrs)
                .process(r#"<span onclick="x()" style="color:red" onmouseover="y">x</span>"#),
            "<span>x</span>"
        );
    }

    #[test]
    fn conflicting_stored_declarations_of_one_attribute_are_dropped() {
        let tags = vec!["code".to_string()];
        let attrs = std::collections::BTreeMap::from([(
            "code".to_string(),
            vec!["class".to_string(), r#"class="a""#.to_string()],
        )]);
        assert_eq!(
            ConfiguredHtmlFilter::new(&tags, &attrs).process(r#"<code class="a">x</code>"#),
            "<code>x</code>"
        );
    }
}
