//! Theme engine with Tera templates and suggestion resolution.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use dashmap::DashMap;
use std::collections::HashMap;
use tera::Tera;
use tracing::debug;

use crate::content::FilterPipeline;
use crate::form::Form;
use crate::metrics::{CacheName, Metrics};
use crate::services::locale::LocaleService;

use super::asset_version::{AssetVersions, SharedVersions};
use super::render::RenderTreeConsumer;

/// The `text_format` Tera filter: `{{ value | text_format(format=fmt) }}`.
///
/// A struct rather than a closure so it can report [`tera::Filter::is_safe`]
/// as `true`: every pipeline [`FilterPipeline::for_format`] builds, including
/// `full_html`'s, is sanitized before it is returned, so Tera does not need to
/// HTML-escape the result and a template does not need `| safe`.
struct TextFormatFilter;

impl tera::Filter for TextFormatFilter {
    fn filter(
        &self,
        value: &tera::Value,
        args: &std::collections::HashMap<String, tera::Value>,
    ) -> tera::Result<tera::Value> {
        let text = tera::try_get_value!("text_format", "value", String, value);
        let format = args
            .get("format")
            .and_then(|v| v.as_str())
            .unwrap_or("plain_text");
        let pipeline = FilterPipeline::for_format(format);
        Ok(tera::Value::String(pipeline.process(&text)))
    }

    fn is_safe(&self) -> bool {
        true
    }
}

/// What a render is for: an `/admin` page or not, and which site.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderScope {
    /// An `/admin` page, drawn by the network's admin theme.
    pub admin: bool,
    /// The site whose theme draws every other page.
    pub tenant: uuid::Uuid,
}

tokio::task_local! {
    /// The render scope of the request being handled, set by
    /// [`scope_request`]; outside a request (a background task) it is
    /// unset, and the stock theme renders with its own defaults, never the
    /// default tenant's theme (themes part (b), "No default tenant
    /// fallback").
    static RENDER_SCOPE: RenderScope;
}

tokio::task_local! {
    /// Set by [`in_preview`].
    static PREVIEW: Arc<(uuid::Uuid, super::choice::SiteTheme)>;
}

/// Run `f`, a request for `path`, with the theme chosen for that path: the
/// admin theme for `/admin`, the site's theme otherwise. The site is the
/// request's hosted tenancy scope (`crate::tenant_scope`), or the default
/// tenant outside one, which is every request on a single site install.
pub async fn scope_request<F: std::future::Future>(path: &str, f: F) -> F::Output {
    let tenant = crate::tenant_scope::tenant().unwrap_or(crate::models::tenant::DEFAULT_TENANT_ID);
    scope_request_for(path, tenant, f).await
}

/// [`scope_request`] for a request resolved to `tenant`.
pub async fn scope_request_for<F: std::future::Future>(
    path: &str,
    tenant: uuid::Uuid,
    f: F,
) -> F::Output {
    let scope = RenderScope {
        admin: ThemeEngine::is_admin_path(path),
        tenant,
    };
    RENDER_SCOPE.scope(scope, f).await
}

/// The render scope `f` runs in, when one is current.
pub fn current_render_scope() -> Option<RenderScope> {
    RENDER_SCOPE.try_with(|scope| *scope).ok()
}

/// Run `f`, the preview page's render, drawing `tenant` with `site`, an
/// owner's unsaved theme and settings (themes part (l)), in place of the
/// map's entry, and linking the preview stylesheet in place of the hashed one.
pub async fn in_preview<F: std::future::Future>(
    tenant: uuid::Uuid,
    site: super::choice::SiteTheme,
    f: F,
) -> F::Output {
    PREVIEW.scope(Arc::new((tenant, site)), f).await
}

/// `f` of the entry a front end render draws `tenant` with: the preview's
/// inside [`in_preview`] for its site, the map's otherwise.
fn with_site<R>(
    map: &super::choice::ThemeMap,
    tenant: uuid::Uuid,
    f: impl FnOnce(&super::choice::SiteTheme) -> R,
) -> R {
    match PREVIEW.try_with(Arc::clone) {
        Ok(preview) if preview.0 == tenant => f(&preview.1),
        _ => f(map.site(tenant)),
    }
}

/// The current render scope's site, as a front end (not `/admin`) scope:
/// what a mail a request sends after its answer renders in.
pub fn current_site_scope() -> Option<RenderScope> {
    current_render_scope().map(|scope| RenderScope {
        admin: false,
        ..scope
    })
}

/// Run `f` in `scope`, or in no render scope for `None`: how a task spawned
/// off a request (a mail sent after the response) names the site it
/// renders for, since a spawned task does not inherit the request's.
pub async fn in_render_scope<F: std::future::Future>(
    scope: Option<RenderScope>,
    f: F,
) -> F::Output {
    match scope {
        Some(scope) => RENDER_SCOPE.scope(scope, f).await,
        None => f.await,
    }
}

/// The themes in use: their machine names, `stock` for the stock theme.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ActiveThemes {
    /// Every page outside `/admin` on the default tenant.
    pub default: String,
    /// `/admin` pages.
    pub admin: String,
}

impl Default for ActiveThemes {
    fn default() -> Self {
        Self {
            default: super::registry::STOCK.to_string(),
            admin: super::registry::STOCK.to_string(),
        }
    }
}

/// Whether `name`, the part of a `language-` class after the prefix, is a
/// language name: lowercase ASCII letters, digits, `+`, `#` and `-`, at most
/// 32 of them, so the class cannot carry an arbitrary value.
pub(crate) fn is_language_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 32
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'#' | b'-')
        })
}

/// Whether one class value survives sanitization on `element`: a language
/// name ([`is_language_name`]) syntect knows on `code`, a highlighted
/// token's `tok-` class (lowercase letters and `-`) on a span, and nothing
/// else.
fn is_allowed_class(element: &str, class: &str) -> bool {
    match element {
        "code" => class.strip_prefix("language-").is_some_and(|name| {
            is_language_name(name) && crate::content::block_render::is_known_language(name)
        }),
        "span" => class
            .strip_prefix(crate::content::block_render::TOKEN_CLASS_PREFIX)
            .is_some_and(|atom| {
                !atom.is_empty() && atom.bytes().all(|b| b.is_ascii_lowercase() || b == b'-')
            }),
        _ => false,
    }
}

/// Whether a `class` value on a table cell or footnote element survives
/// sanitizing: exactly the values [`markdown_events`] writes, on the element it
/// writes them on.
fn is_allowed_extension_class(element: &str, class: &str) -> bool {
    match element {
        "th" | "td" => matches!(class, "align-left" | "align-center" | "align-right"),
        "sup" => matches!(class, "footnote-reference" | "footnote-definition-label"),
        "div" => class == "footnote-definition",
        _ => false,
    }
}

/// Whether an `id` value survives sanitizing: only the footnote anchors
/// [`markdown_events`] writes, `fn-<n>` on a definition and `fnref-<n>` on a
/// reference. Any other id, including one written as raw HTML in the source,
/// is removed, so Markdown cannot claim an id a template or a heading owns.
fn is_allowed_id(element: &str, id: &str) -> bool {
    let number = match element {
        "div" => id.strip_prefix("fn-"),
        "a" => id.strip_prefix("fnref-"),
        _ => None,
    };
    number.is_some_and(|n| !n.is_empty() && n.len() <= 6 && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Whether one `class` value survives the Markdown sanitizer
/// ([`crate::content::Policy::Markdown`]) on `element`: a code block's language
/// or a highlighter's token ([`is_allowed_class`]), or what
/// [`markdown_events`] writes on a table cell or a footnote
/// ([`is_allowed_extension_class`]).
pub(crate) fn is_allowed_markdown_class(element: &str, class: &str) -> bool {
    is_allowed_class(element, class) || is_allowed_extension_class(element, class)
}

/// Whether an `id` value survives the Markdown sanitizer: [`is_allowed_id`].
pub(crate) fn is_allowed_markdown_id(element: &str, id: &str) -> bool {
    is_allowed_id(element, id)
}

/// The Markdown every Trovato site renders: CommonMark plus the GitHub
/// extensions people write without thinking of them as extensions — tables,
/// footnotes, strikethrough and task lists.
///
/// Nothing else: smart punctuation, heading attributes, definition lists, math
/// and the rest would change what existing text renders as.
const MARKDOWN_OPTIONS: pulldown_cmark::Options = pulldown_cmark::Options::ENABLE_TABLES
    .union(pulldown_cmark::Options::ENABLE_FOOTNOTES)
    .union(pulldown_cmark::Options::ENABLE_STRIKETHROUGH)
    .union(pulldown_cmark::Options::ENABLE_TASKLISTS);

/// The parser's events, with the extensions' markup rewritten into the shape
/// the Markdown sanitizer ([`crate::content::Policy::Markdown`]) lets through.
///
/// - A table cell is written here rather than by pulldown-cmark, with its
///   column's alignment as an `align-left`, `align-center` or `align-right`
///   class instead of an inline `style`.
/// - A footnote reference links to `#fn-<n>`, the first reference to each
///   note carries `id="fnref-<n>"`, and the definition carries `id="fn-<n>"`,
///   numbered in order of first appearance. Numbers rather than the author's
///   label, so an id is always valid and never collides with a heading's or a
///   template's.
/// - Strikethrough is `~~text~~` only. pulldown-cmark, like the GFM spec,
///   also strikes a pair of single tildes, which would turn "~1,200 lines …
///   ~4%" in existing text into struck-out text; a single tilde stays a tilde.
fn markdown_events<'a>(source: &'a str) -> impl Iterator<Item = pulldown_cmark::Event<'a>> {
    use pulldown_cmark::{Alignment, CowStr, Event, Tag, TagEnd};

    let mut alignments: Vec<Alignment> = Vec::new();
    let mut in_head = false;
    let mut column = 0usize;
    let mut numbers: std::collections::HashMap<CowStr<'a>, usize> =
        std::collections::HashMap::new();
    let mut referenced: std::collections::HashSet<usize> = std::collections::HashSet::new();
    // One entry per open strikethrough: whether it is a real `~~` one.
    let mut struck: Vec<bool> = Vec::new();

    pulldown_cmark::Parser::new_ext(source, MARKDOWN_OPTIONS)
        .into_offset_iter()
        .map(move |(event, range)| {
            let mut number_of = |name: CowStr<'a>| {
                let next = numbers.len() + 1;
                *numbers.entry(name).or_insert(next)
            };
            match event {
                Event::Start(Tag::Table(columns)) => {
                    alignments.clone_from(&columns);
                    Event::Start(Tag::Table(columns))
                }
                Event::Start(Tag::TableHead) => {
                    in_head = true;
                    column = 0;
                    event
                }
                Event::End(TagEnd::TableHead) => {
                    in_head = false;
                    event
                }
                Event::Start(Tag::TableRow) => {
                    column = 0;
                    event
                }
                Event::Start(Tag::TableCell) => {
                    let cell = if in_head { "th" } else { "td" };
                    let class = match alignments.get(column) {
                        Some(Alignment::Left) => " class=\"align-left\"",
                        Some(Alignment::Center) => " class=\"align-center\"",
                        Some(Alignment::Right) => " class=\"align-right\"",
                        Some(Alignment::None) | None => "",
                    };
                    Event::Html(format!("<{cell}{class}>").into())
                }
                Event::End(TagEnd::TableCell) => {
                    column += 1;
                    Event::Html(if in_head { "</th>" } else { "</td>" }.into())
                }
                Event::FootnoteReference(name) => {
                    let n = number_of(name);
                    let id = if referenced.insert(n) {
                        format!(" id=\"fnref-{n}\"")
                    } else {
                        String::new()
                    };
                    Event::InlineHtml(
                        format!(
                            "<sup class=\"footnote-reference\"><a href=\"#fn-{n}\"{id}>{n}</a></sup>"
                        )
                        .into(),
                    )
                }
                Event::Start(Tag::FootnoteDefinition(name)) => {
                    let n = number_of(name);
                    Event::Html(
                        format!(
                            "<div class=\"footnote-definition\" id=\"fn-{n}\">\
                             <sup class=\"footnote-definition-label\">{n}</sup>"
                        )
                        .into(),
                    )
                }
                Event::End(TagEnd::FootnoteDefinition) => Event::Html("</div>\n".into()),
                Event::Start(Tag::Strikethrough) => {
                    let double = source.get(range).is_some_and(|s| s.starts_with("~~"));
                    struck.push(double);
                    if double {
                        event
                    } else {
                        Event::Text("~".into())
                    }
                }
                Event::End(TagEnd::Strikethrough) => {
                    if struck.pop().unwrap_or(true) {
                        event
                    } else {
                        Event::Text("~".into())
                    }
                }
                other => other,
            }
        })
}

/// The bytes of fenced code one Markdown render highlights, across all its
/// fences. A long Rust file of 71 KB took about 49 ms to highlight and
/// sanitize as Markdown in a release build, about what the old inline
/// highlighting took for the same file, so this budget keeps a render's
/// highlighting under that however many fences it has. A fence that does
/// not fit in what is left is drawn as escaped plain text.
const HIGHLIGHT_BUDGET: usize = 64 * 1024;

/// `events` with each fenced code block that names a language drawn by
/// [`crate::content::block_render::code_block`], highlighted as a block
/// editor code block is while the render's [`HIGHLIGHT_BUDGET`] lasts. The
/// language is the info string's first word.
fn highlight_fences<'a>(
    events: impl Iterator<Item = pulldown_cmark::Event<'a>>,
) -> impl Iterator<Item = pulldown_cmark::Event<'a>> {
    use crate::content::block_render::{code_block, plain_code_block};
    use pulldown_cmark::{CodeBlockKind, CowStr, Event, Tag, TagEnd};

    let mut budget = HIGHLIGHT_BUDGET;
    let mut fence: Option<(CowStr<'a>, String)> = None;
    events.filter_map(move |event| {
        if let Some((_, code)) = fence.as_mut() {
            return match event {
                Event::Text(text) => {
                    code.push_str(&text);
                    None
                }
                Event::End(TagEnd::CodeBlock) => {
                    let (info, code) = fence.take()?;
                    // `rust,ignore`, as rustdoc writes it, is Rust.
                    let language = info
                        .split(|c: char| c.is_whitespace() || c == ',')
                        .next()
                        .unwrap_or_default();
                    let mut block = if code.len() <= budget {
                        budget -= code.len();
                        code_block(&code, language)
                    } else {
                        plain_code_block(&code, language)
                    };
                    block.push('\n');
                    Some(Event::Html(block.into()))
                }
                event => Some(event),
            };
        }
        match event {
            Event::Start(Tag::CodeBlock(CodeBlockKind::Fenced(info)))
                if !info.trim().is_empty() =>
            {
                fence = Some((info, String::new()));
                None
            }
            event => Some(event),
        }
    })
}

/// Render Markdown to sanitized HTML, rewriting headings so none is above
/// `min_heading` (1 leaves them alone).
///
/// The only place in the kernel Markdown becomes HTML. The `markdown` Tera
/// filter and the page builder's rich text fields both come through here, so
/// one set of options decides what Markdown means (CommonMark plus tables,
/// footnotes, strikethrough and task lists) and one sanitizer decides what it
/// may produce: raw HTML in the source is cleaned, a code block keeps the class
/// it needs to be highlighted, a table cell keeps its alignment.
pub fn render_markdown(text: &str, min_heading: usize) -> String {
    let processed = if min_heading > 1 {
        crate::content::page_builder::rewrite_markdown_headings(text, min_heading)
    } else {
        text.to_string()
    };

    let mut html_output = String::new();
    pulldown_cmark::html::push_html(
        &mut html_output,
        highlight_fences(markdown_events(&processed)),
    );

    // Sanitize to prevent XSS from raw HTML in Markdown, keeping the
    // classes a code block and a table need.
    FilterPipeline::sanitize(crate::content::Policy::Markdown, &html_output)
}

/// CLDR-based localized month names for supported locales.
///
/// Covers 14 languages with genitive forms where applicable (e.g.,
/// Polish uses genitive case for month names in dates: "marca" not "marzec").
/// Unknown locales fall back to English.
pub(crate) fn localized_month_name(month: u32, locale: &str) -> &'static str {
    let primary = locale.split('-').next().unwrap_or(locale);
    let idx = month.saturating_sub(1).min(11) as usize;
    static EN: [&str; 12] = [
        "January",
        "February",
        "March",
        "April",
        "May",
        "June",
        "July",
        "August",
        "September",
        "October",
        "November",
        "December",
    ];
    static DE: [&str; 12] = [
        "Januar",
        "Februar",
        "März",
        "April",
        "Mai",
        "Juni",
        "Juli",
        "August",
        "September",
        "Oktober",
        "November",
        "Dezember",
    ];
    static FR: [&str; 12] = [
        "janvier",
        "février",
        "mars",
        "avril",
        "mai",
        "juin",
        "juillet",
        "août",
        "septembre",
        "octobre",
        "novembre",
        "décembre",
    ];
    static ES: [&str; 12] = [
        "enero",
        "febrero",
        "marzo",
        "abril",
        "mayo",
        "junio",
        "julio",
        "agosto",
        "septiembre",
        "octubre",
        "noviembre",
        "diciembre",
    ];
    static IT: [&str; 12] = [
        "gennaio",
        "febbraio",
        "marzo",
        "aprile",
        "maggio",
        "giugno",
        "luglio",
        "agosto",
        "settembre",
        "ottobre",
        "novembre",
        "dicembre",
    ];
    static PT: [&str; 12] = [
        "janeiro",
        "fevereiro",
        "março",
        "abril",
        "maio",
        "junho",
        "julho",
        "agosto",
        "setembro",
        "outubro",
        "novembro",
        "dezembro",
    ];
    static NL: [&str; 12] = [
        "januari",
        "februari",
        "maart",
        "april",
        "mei",
        "juni",
        "juli",
        "augustus",
        "september",
        "oktober",
        "november",
        "december",
    ];
    static PL: [&str; 12] = [
        "stycznia",
        "lutego",
        "marca",
        "kwietnia",
        "maja",
        "czerwca",
        "lipca",
        "sierpnia",
        "września",
        "października",
        "listopada",
        "grudnia",
    ];
    static RU: [&str; 12] = [
        "января",
        "февраля",
        "марта",
        "апреля",
        "мая",
        "июня",
        "июля",
        "августа",
        "сентября",
        "октября",
        "ноября",
        "декабря",
    ];
    static AR: [&str; 12] = [
        "يناير",
        "فبراير",
        "مارس",
        "أبريل",
        "مايو",
        "يونيو",
        "يوليو",
        "أغسطس",
        "سبتمبر",
        "أكتوبر",
        "نوفمبر",
        "ديسمبر",
    ];
    static HE: [&str; 12] = [
        "ינואר",
        "פברואר",
        "מרץ",
        "אפריל",
        "מאי",
        "יוני",
        "יולי",
        "אוגוסט",
        "ספטמבר",
        "אוקטובר",
        "נובמבר",
        "דצמבר",
    ];
    match primary {
        "de" => DE[idx],
        "fr" => FR[idx],
        "es" => ES[idx],
        "it" => IT[idx],
        "pt" => PT[idx],
        "nl" => NL[idx],
        "pl" => PL[idx],
        "ru" => RU[idx],
        "ar" => AR[idx],
        "he" => HE[idx],
        _ => EN[idx],
    }
}

/// Format a date using CLDR locale conventions with correct month names.
///
/// Produces locale-appropriate date strings with localized month names,
/// correct day/month ordering, and locale-specific formatting:
/// - English: "March 30, 2026"
/// - German:  "30. März 2026"
/// - Japanese: "2026年3月30日"
/// - Arabic:  "30 مارس 2026"
pub(crate) fn format_date_localized(dt: &chrono::DateTime<chrono::Utc>, locale: &str) -> String {
    let primary = locale.split('-').next().unwrap_or(locale);
    let day = dt.format("%-d").to_string();
    let month_num = dt.format("%-m").to_string();
    let year = dt.format("%Y").to_string();
    let month_name = localized_month_name(dt.format("%m").to_string().parse().unwrap_or(1), locale);

    match primary {
        "de" => format!("{day}. {month_name} {year}"),
        "fr" | "it" | "nl" | "pl" | "ru" => format!("{day} {month_name} {year}"),
        "es" | "pt" => format!("{day} de {month_name} de {year}"),
        "ja" | "zh" => format!("{year}年{month_num}月{day}日"),
        "ko" => format!("{year}년 {month_num}월 {day}일"),
        "ar" => format!("{day} {month_name} {year}"),
        "he" => format!("{day} ב{month_name} {year}"),
        _ => format!("{month_name} {day}, {year}"),
    }
}
/// `date` (already localized) with the time of day: `{date}, {time}` in
/// most languages, the 24 hour clock everywhere but English.
pub(crate) fn format_date_time_localized(
    date: &str,
    dt: &chrono::DateTime<chrono::Utc>,
    locale: &str,
) -> String {
    let primary = locale.split('-').next().unwrap_or(locale);
    match primary {
        "en" => format!("{date} at {}", dt.format("%-I:%M %p")),
        "ja" | "zh" | "ko" => format!("{date} {}", dt.format("%H:%M")),
        _ => format!("{date}, {}", dt.format("%H:%M")),
    }
}

use trovato_sdk::render::RenderElement;
use trovato_sdk::types::Item;

/// One template file that does not parse (B138).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BrokenTemplate {
    /// The file on disk.
    pub path: PathBuf,
    /// Tera's parse message, with the line and column it points at.
    pub message: String,
}

/// Every template on a search path that does not parse (B138).
///
/// Building the engine used to fail with "failed to load templates from the
/// search path" and nothing else in the error's own message, so a log line
/// formatted with `%` did not say which file was at fault. This names every
/// broken file, by path, with Tera's message, so an operator fixes them all in
/// one pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TemplateParseError {
    pub broken: Vec<BrokenTemplate>,
}

impl TemplateParseError {
    /// The same report with each path shown relative to `base` where it lies
    /// under it: what the appearance screen shows for a theme, so a theme's
    /// error names `templates/base.html` and not the server's directory tree.
    pub fn relative_to(&self, base: &Path) -> String {
        self.describe(|path| {
            path.strip_prefix(base)
                .unwrap_or(path)
                .display()
                .to_string()
        })
    }

    fn describe(&self, show: impl Fn(&Path) -> String) -> String {
        match self.broken.as_slice() {
            [one] => format!(
                "template {} does not parse: {}",
                show(&one.path),
                one.message
            ),
            many => {
                let mut out = format!("{} templates do not parse:", many.len());
                for b in many {
                    out.push_str(&format!("\n{}: {}", show(&b.path), b.message));
                }
                out
            }
        }
    }
}

impl std::fmt::Display for TemplateParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.describe(|path| path.display().to_string()))
    }
}

impl std::error::Error for TemplateParseError {}

/// A Tera error and every error under it, as one string: Tera puts the
/// parse message with its line in a source error, under a generic one.
pub(crate) fn tera_error_text(e: &tera::Error) -> String {
    let mut text = e.to_string();
    let mut source = std::error::Error::source(e);
    while let Some(inner) = source {
        text.push_str(": ");
        text.push_str(&inner.to_string());
        source = inner.source();
    }
    text.trim().to_string()
}

/// Parse each file on its own, before Tera loads them together, so a syntax
/// error is reported against its file and every broken file is found, not
/// only the first. Only the templates that will be loaded are checked: one a
/// later root replaces is never parsed, as before.
fn check_templates_parse(files: &[(PathBuf, Option<String>)]) -> Result<(), TemplateParseError> {
    let mut broken = Vec::new();
    for (path, name) in files {
        let name = name.as_deref().unwrap_or_default();
        let message = match std::fs::read_to_string(path) {
            Ok(source) => {
                match tera::Template::new(name, Some(path.display().to_string()), &source) {
                    Ok(_) => continue,
                    Err(e) => tera_error_text(&e),
                }
            }
            Err(e) => format!("cannot be read: {e}"),
        };
        broken.push(BrokenTemplate {
            path: path.clone(),
            message,
        });
    }
    if broken.is_empty() {
        Ok(())
    } else {
        Err(TemplateParseError { broken })
    }
}

/// The template families a plugin may not ship: a page, the document around
/// it, and the maintenance page. With one, a plugin could draw an admin or
/// account page itself (`page--admin--people.html`), around content and forms
/// it does not own (B364). A theme is not a plugin and may ship them.
const PAGE_TEMPLATE_FAMILIES: &[&str] = &["page", "html", "maintenance"];

/// Whether a plugin may ship the template `name` (its path under the
/// plugin's `templates/`): not one whose name starts with one of
/// [`PAGE_TEMPLATE_FAMILIES`] (`page.html`, `page--front.html`, `html.html`,
/// `maintenance.html`, and anything else so named at the top of the
/// directory). A template in a subdirectory (`elements/page-card.html`) is
/// not a page.
///
/// A stopgap until templates have owners: a later change says which
/// templates each plugin owns.
pub(crate) fn plugin_may_ship(name: &str) -> bool {
    !PAGE_TEMPLATE_FAMILIES
        .iter()
        .any(|family| name.starts_with(family))
}

/// Log, once per process for each plugin and file, that the plugin's
/// template `name` was not loaded: the search path is loaded again for each
/// theme, and the reason does not change.
fn warn_refused_template_once(plugin: &str, name: &str) {
    static WARNED: std::sync::LazyLock<parking_lot::Mutex<std::collections::HashSet<String>>> =
        std::sync::LazyLock::new(Default::default);
    if WARNED.lock().insert(format!("{plugin}\0{name}")) {
        tracing::warn!(
            plugin = %plugin,
            template = %name,
            "refused a plugin template: a plugin may not ship a page, html or maintenance \
             template; the kernel's or the theme's is used"
        );
    }
}

/// Whether a template may be loaded under the display template lint
/// ([`crate::display::lint`]): a display template (`lens/`, `looks/`,
/// `spreads/`) that prints anything but the tree's `html` or the sanitised
/// plugin fragment unescaped is disabled with an error naming its file and
/// line; so is one that does not parse. The template of that name it
/// overrides is loaded in its place, or, with none, the page falls back to
/// the next suggestion. Never a failed start. Any other template, and one
/// that cannot be read (which the parse check reports), passes.
fn lint_display_template(path: &Path, name: Option<&str>) -> bool {
    if !name.is_some_and(crate::display::lint::applies_to) {
        return true;
    };
    let Ok(source) = std::fs::read_to_string(path) else {
        return true;
    };
    let name = name.unwrap_or_default();
    if let Err(e) = tera::Template::new(name, Some(path.display().to_string()), &source) {
        tracing::error!(
            template = %path.display(),
            error = %tera_error_text(&e),
            "display template does not parse; disabled"
        );
        return false;
    }
    // A plugin's display template is read under the plugin rules: `safe`
    // only on the tree's row, field and group markup, includes only of its
    // own display templates, no inline script, style or event handler.
    // Its name must belong to a definition the same plugin declares, so it
    // never draws in place of the kernel's or another plugin's template, and
    // no plugin ships a lens template.
    let problems = match crate::display::plugin_defs::plugin_template_root(path) {
        Some((root, plugin)) => {
            let mut problems = crate::display::lint::check_plugin(&source, &|n| {
                crate::display::plugin_defs::own_template(root, n)
            });
            problems.extend(crate::display::plugin_defs::template_name_problem(
                plugin, name,
            ));
            problems
        }
        None => crate::display::lint::check(&source),
    };
    if problems.is_empty() {
        return true;
    }
    tracing::error!(
        template = %path.display(),
        problems = %problems.join("; "),
        "display template refused by the template lint; disabled"
    );
    false
}

/// `files` without every display template whose inheritance cannot resolve:
/// one that `extends` or imports macros from a template not loaded (a
/// missing file, or one the lint refused), or that pulls itself in again
/// through `extends`, `import` or `include`. Tera refuses such a set whole
/// when it is loaded, and an include cycle recurses without end when drawn,
/// so each is disabled alone with an error naming its file, and the
/// templates it breaks follow it: never a failed start. A template that does
/// not parse is left for the parse check to name.
fn drop_unresolved_display_templates(
    mut files: Vec<(PathBuf, Option<String>)>,
) -> Vec<(PathBuf, Option<String>)> {
    // What each display template needs loaded (its parent and macro
    // files), and every template it names literally.
    let mut nodes: HashMap<String, (Vec<String>, Vec<String>)> = HashMap::new();
    for (path, name) in &files {
        let Some(name) = name
            .as_deref()
            .filter(|n| crate::display::lint::applies_to(n))
        else {
            continue;
        };
        let Ok(source) = std::fs::read_to_string(path) else {
            continue;
        };
        let Ok(template) = tera::Template::new(name, None, &source) else {
            continue;
        };
        let mut needs: Vec<String> = template.parent.into_iter().collect();
        needs.extend(template.imported_macro_files.into_iter().map(|(f, _)| f));
        nodes.insert(
            name.to_string(),
            (needs, crate::display::lint::pulled_in(&source)),
        );
    }
    // Whether `from` reaches `to` through the names display templates pull
    // in.
    let reaches = |nodes: &HashMap<String, (Vec<String>, Vec<String>)>, from: &str, to: &str| {
        let mut stack = vec![from.to_string()];
        let mut seen = std::collections::HashSet::new();
        while let Some(at) = stack.pop() {
            let Some((_, pulls)) = nodes.get(&at) else {
                continue;
            };
            for next in pulls {
                if next == to {
                    return true;
                }
                if seen.insert(next.clone()) {
                    stack.push(next.clone());
                }
            }
        }
        false
    };
    loop {
        let loaded: std::collections::HashSet<&str> =
            files.iter().filter_map(|(_, n)| n.as_deref()).collect();
        let broken = nodes.iter().find_map(|(name, (needs, _))| {
            if let Some(missing) = needs.iter().find(|n| !loaded.contains(n.as_str())) {
                return Some((
                    name.clone(),
                    format!("it needs {missing}, which is not loaded"),
                ));
            }
            reaches(&nodes, name, name)
                .then(|| (name.clone(), "it pulls itself in again".to_string()))
        });
        let Some((name, why)) = broken else {
            break;
        };
        if let Some(at) = files.iter().position(|(_, n)| n.as_deref() == Some(&name)) {
            let (path, _) = files.remove(at);
            tracing::error!(
                template = %path.display(),
                problem = %why,
                "display template's inheritance does not resolve; disabled"
            );
        }
        nodes.remove(&name);
    }
    files
}

/// The per site theme map, shared by the engine and the Tera functions that
/// read it.
type SharedMap = Arc<std::sync::RwLock<Arc<super::choice::ThemeMap>>>;

/// The map in `shared`, a poisoned lock read through.
fn read_map(shared: &SharedMap) -> Arc<super::choice::ThemeMap> {
    match shared.read() {
        Ok(map) => map.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

/// Each loaded theme's own sheets along its `base` chain
/// ([`chain_stylesheets`]), by machine name: the themes a render can be drawn
/// by besides stock. Filled as [`ThemeEngine::with_themes`] loads them.
type ChainTable = Arc<std::sync::RwLock<HashMap<String, Vec<String>>>>;

/// The URL of a site's compiled sheet, `/_theme/{sha256}.css` (themes
/// part (c)), from its entry in the theme map; the preview's own inside
/// [`in_preview`] for its site, decided as [`with_site`] decides.
fn site_sheet_url(map: &super::choice::ThemeMap, tenant: uuid::Uuid) -> String {
    match PREVIEW.try_with(|preview| preview.0 == tenant) {
        Ok(true) => crate::routes::theme_sheet::PREVIEW_SHEET.to_string(),
        _ => format!("/_theme/{}.css", map.site(tenant).sheet.sha256),
    }
}

/// The stylesheets a page drawn in a render scope links before its page
/// builder sheets, by part, in the order they are linked: see
/// [`site_stylesheets`].
#[derive(Debug, Clone, serde::Serialize)]
struct SiteSheets {
    /// The shared component sheet, `base.css`.
    base: String,
    /// The stock look, `theme.css`, when the stock theme draws the page.
    theme_css: Option<String>,
    /// Otherwise each theme's own sheet along its `base` chain, the farthest
    /// base first.
    chain: Vec<String>,
    /// The site's compiled sheet, outside `/admin`.
    site: Option<String>,
    /// The owner's scheme, when that sheet has scheme blocks (its theme has
    /// palettes): the page then carries the reader's colour scheme control.
    scheme: Option<&'static str>,
    /// The site's body face to preload (its roman file), when its theme is
    /// not stock and the face is a web font.
    font_preload: Option<&'static str>,
}

impl SiteSheets {
    /// Every sheet, in the order `base.html` links them.
    fn into_list(self) -> Vec<String> {
        let mut out = vec![self.base];
        out.extend(self.theme_css);
        out.extend(self.chain);
        out.extend(self.site);
        out
    }
}

/// The stylesheets a page drawn in `scope` links before its page builder
/// sheets: the shared `base.css`; the stock look `theme.css` when the stock
/// theme draws it, otherwise each theme's own sheet along its `base` chain;
/// then the site's compiled sheet, outside `/admin`.
///
/// `base.html` links exactly these (`site_stylesheets()`, by part), and the
/// page builder canvas links them for the site's front end
/// (`canvas_stylesheets()`, as one list), so the canvas is styled as the
/// page is.
fn site_stylesheets(
    map: &SharedMap,
    chains: &ChainTable,
    versions: &SharedVersions,
    scope: Option<RenderScope>,
) -> SiteSheets {
    let versions = versions.read();
    let map = read_map(map);
    let theme = match scope {
        None => super::registry::STOCK.to_string(),
        Some(scope) if scope.admin => map.admin.clone(),
        Some(scope) => with_site(&map, scope.tenant, |site| site.theme.clone()),
    };
    let chain = match chains.read() {
        Ok(table) => table.get(&theme).cloned(),
        Err(poisoned) => poisoned.into_inner().get(&theme).cloned(),
    };
    let (theme_css, chain) = match chain {
        // A theme that is loaded draws the page with its own sheets.
        Some(chain) => (None, chain),
        // The stock theme, and the stock set drawing for a theme that is
        // not loaded ([`ThemeEngine::tera`]).
        None => (Some(versions.address("/static/css/theme.css")), Vec::new()),
    };
    let (site, scheme, font_preload) = match scope.filter(|scope| !scope.admin) {
        None => (None, None, None),
        Some(scope) => with_site(&map, scope.tenant, |entry| {
            (
                Some(site_sheet_url(&map, scope.tenant)),
                entry
                    .palette
                    .is_some()
                    .then(|| entry.settings.scheme.as_str()),
                (entry.theme != super::registry::STOCK)
                    .then(|| super::webfont::preload_url(entry.settings.font_body))
                    .flatten(),
            )
        }),
    };
    SiteSheets {
        base: versions.address("/static/css/base.css"),
        theme_css,
        chain,
        site,
        scheme,
        font_preload,
    }
}

/// A theme's static files, each relative path with the content hash of the
/// file served under it: the theme's own `static/` over its bases', the
/// precedence `/static/themes/<machine name>/` serves with. Computed once,
/// when the theme is loaded (themes are read at start).
fn theme_file_hashes(info: &super::registry::ThemeInfo) -> HashMap<String, String> {
    crate::routes::static_files::content_hashes(&info.chain_static_dirs())
}

/// The URL of a theme's static file, versioned by its content hash, or by
/// the install's version for a file the theme does not have (a stock static
/// file it falls back to). The file's name never changes, so no versioned URL
/// ever 404s.
fn theme_asset_url(machine_name: &str, path: &str, versions: &SharedVersions) -> String {
    versions
        .read()
        .address(&format!("/static/themes/{machine_name}/{path}"))
}

/// The stylesheets `base.html` links for `info` after `base.css`: each
/// theme's own `static/css/<machine name>.css` along the `base` chain, the
/// farthest base first and `info` last, where that theme has the file.
/// Stock adds none.
fn chain_stylesheets(info: &super::registry::ThemeInfo) -> Vec<String> {
    info.chain_dirs()
        .iter()
        .filter_map(|dir| {
            let name = dir.file_name()?.to_str()?;
            if !super::registry::is_machine_name(name) {
                return None;
            }
            let path = format!("css/{name}.css");
            let file = dir.join("static").join(&path);
            let content = std::fs::read(&file).ok()?;
            let hash = hex::encode(<sha2::Sha256 as sha2::Digest>::digest(&content));
            Some(format!("/static/themes/{name}/{path}?v={}", &hash[..16]))
        })
        .collect()
}

/// Whether `path` may name a theme static file in `theme_asset()`: a
/// relative path of letters, digits, `.`, `_`, `-` and `/`, with no `..`
/// anywhere (the static route refuses any path containing it, so a file
/// named `logo..old.svg` could never be served) and no empty or `.` part, so
/// the URL needs no escaping and is always one the route serves.
fn is_asset_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b'/'))
        && !path.contains("..")
        && path.split('/').all(|part| !part.is_empty() && part != ".")
}

/// Theme engine for rendering templates.
pub struct ThemeEngine {
    /// Tera template engine instance: the stock theme.
    tera: Tera,
    /// The deployment's themes, each the stock search path with the theme's
    /// templates laid over it (`theme::registry`).
    themes: Vec<(super::registry::ThemeInfo, Tera)>,
    /// The deployment's themes whose templates did not load, each with the
    /// reason, paths relative to the theme directory (B138). Listed on the
    /// appearance screen as unusable; never active.
    refused: Vec<(super::registry::ThemeInfo, String)>,
    /// Which theme each site renders with and its settings, and the admin
    /// theme (`theme::choice`), rebuilt from `site_config` at start and on
    /// every `Themes` generation bump: no query per request.
    /// Shared with each template set's `site_stylesheet()` function, which
    /// links the request's site's sheet.
    map: SharedMap,
    /// Each loaded theme's chain sheets, shared with each template set's
    /// `site_stylesheets()` and `canvas_stylesheets()` functions.
    chains: ChainTable,
    /// The version each static address carries, shared with each template
    /// set's `asset_version()`, `theme_asset()`, `site_stylesheets()` and
    /// `canvas_stylesheets()` functions.
    versions: SharedVersions,
    /// The compiled per site stylesheets served at `/_theme/{sha256}.css`
    /// (themes part (c)).
    sheets: super::sheet::SheetCache,
    /// The `(tenant, sha256)` rows a request has set out to bring up to
    /// date since the map was last built, so a warm sheet asks for each
    /// repair once rather than on every request; a failed one is forgotten
    /// ([`Self::repair_failed`]) and asked for again.
    repairs: parking_lot::Mutex<std::collections::HashSet<(uuid::Uuid, String)>>,
    /// Each loaded theme's default settings, the stock theme's included.
    defaults: std::collections::HashMap<String, Arc<super::settings::ThemeSettings>>,
    /// Held while the stored theme choice is read and applied
    /// (`registry::load_active`) and while it is stored and applied
    /// (`registry::save_active`). Without it a reload started by a `Themes`
    /// generation bump could read the stored choice, lose the race to a save
    /// on this server, and then apply the older choice over the saved one.
    applying: tokio::sync::Mutex<()>,
    /// How many callers are waiting for `applying`.
    applying_waiters: std::sync::atomic::AtomicUsize,
    /// Cache mapping suggestion lists to resolved template names.
    suggestion_cache: DashMap<String, String>,
    /// Counts `suggestion_cache` hits and misses.
    metrics: Arc<Metrics>,
    /// Render tree consumer for RenderElement → HTML.
    render_consumer: RenderTreeConsumer,
    /// The page builder components pages may use: the standard set and the
    /// enabled plugins'. The standard set until [`Self::with_components`].
    components: Arc<crate::content::page_builder_components::ComponentRegistry>,
    /// The enabled plugins' template directories, by plugin name: on the
    /// search path like any other, but held to [`plugin_may_ship`] (B364).
    plugin_templates: Vec<(String, PathBuf)>,
    /// The themes whose page template draws the menus itself
    /// ([`draws_menus_itself`]).
    own_menus: std::collections::HashSet<String>,
}

/// What a page template reads to know a tile draws the account links: one that
/// names it leaves every standard menu to its tile when there is one
/// (`services::standard_menus`).
const READS_MENU_TILES: &str = "account_in_tiles";

/// Whether a page template found along `dirs`, the last one of a name being
/// the one in use, draws the menus itself whatever tiles there are: it neither
/// reads [`READS_MENU_TILES`] nor extends a page template that may.
fn draws_menus_itself(dirs: &[PathBuf]) -> bool {
    let mut pages: std::collections::HashMap<String, PathBuf> = std::collections::HashMap::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            continue;
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
                continue;
            };
            let front = name == "page.html"
                || (name.starts_with("page--")
                    && !name.starts_with("page--admin")
                    && name.ends_with(".html"));
            if front {
                pages.insert(name.to_string(), path);
            }
        }
    }
    pages.values().any(|path| {
        std::fs::read_to_string(path).is_ok_and(|source| {
            !source.contains(READS_MENU_TILES) && !source.contains("{% extends \"page")
        })
    })
}

impl ThemeEngine {
    /// Create a new theme engine loading templates from a search path.
    ///
    /// Directories are applied in order and a later one overrides a template of
    /// the same name, so an application can ship its own templates from its own
    /// repository, and customise a kernel template, without editing the kernel
    /// tree in place. A single-element slice reproduces the old behaviour
    /// exactly.
    ///
    /// If a `LocaleService` is provided, a `trans` filter is registered that
    /// translates interface strings.
    fn build_tera(
        template_dirs: &[PathBuf],
        plugin_templates: &[(String, PathBuf)],
        locale: Option<Arc<LocaleService>>,
    ) -> Result<Tera> {
        if template_dirs.is_empty() {
            anyhow::bail!("at least one template directory is required");
        }

        // Every directory is collected into ONE Tera instance rather than one
        // instance per directory that is then extended. Inheritance is the
        // reason: an app template that says
        //   {% extends "gather/query.html" %}
        // has to resolve against the kernel's base template, which lives in a
        // different root. Building a Tera per directory makes that lookup fail
        // at construction time, and the whole engine falls back to empty, so
        // the site silently renders untemplated. One instance, names resolved
        // across all roots, is what makes an overlay usable at all.
        let mut by_name: std::collections::HashMap<String, Vec<PathBuf>> =
            std::collections::HashMap::new();
        let mut order: Vec<String> = Vec::new();

        for dir in template_dirs {
            let plugin = plugin_templates
                .iter()
                .find(|(_, root)| root == dir)
                .map(|(name, _)| name.as_str());
            for (path, name) in Self::collect_templates(dir) {
                if let Some(plugin) = plugin
                    && !plugin_may_ship(&name)
                {
                    warn_refused_template_once(plugin, &name);
                    continue;
                }
                // A later root replaces an earlier template of the same name,
                // which is how an app overrides a kernel template. Every
                // candidate is kept, latest last.
                let candidates = by_name.entry(name.clone()).or_default();
                if candidates.is_empty() {
                    order.push(name);
                }
                candidates.push(path);
            }
        }

        // The latest candidate of each name, except that a display template
        // the lint refuses, or that does not parse, gives way to the one it
        // overrides: a broken override never removes the stock template, and
        // never stops a start.
        let files: Vec<(PathBuf, Option<String>)> = order
            .into_iter()
            .filter_map(|name| {
                let candidates = by_name.get(&name)?;
                candidates
                    .iter()
                    .rev()
                    .find(|path| lint_display_template(path, Some(&name)))
                    .map(|path| (path.clone(), Some(name)))
            })
            .collect();
        let files = drop_unresolved_display_templates(files);

        let mut tera = Tera::default();
        if let Err(e) = tera.add_template_files(files.clone()) {
            // A syntax error is named with its file and Tera's message
            // (B138). The files are parsed one by one only when loading
            // fails: every theme loads the stock templates again, and a
            // second parse of each would double a start's template work.
            check_templates_parse(&files)?;
            // Every file parsed, so this is how they fit together: an
            // `extends` or macro import naming a template that is not loaded.
            anyhow::bail!(
                "templates on the search path do not load together: {}",
                tera_error_text(&e)
            );
        }

        // Register custom filters
        Self::register_filters(&mut tera, locale);

        let template_names: Vec<_> = tera.get_template_names().collect();
        debug!(count = template_names.len(), "loaded templates");
        Ok(tera)
    }

    /// Create a new theme engine loading templates from a search path.
    ///
    /// Directories are applied in order and a later one overrides a template of
    /// the same name. The result is the stock theme; [`Self::with_themes`] adds
    /// the deployment's.
    pub fn new(
        template_dirs: &[PathBuf],
        locale: Option<Arc<LocaleService>>,
        metrics: Arc<Metrics>,
    ) -> Result<Self> {
        Self::with_plugin_templates(&[], template_dirs, locale, metrics)
    }

    /// [`Self::new`] where some of `template_dirs` are enabled plugins'
    /// `templates/` directories, each named by its plugin in
    /// `plugin_templates`. A plugin template that would be a page template is
    /// skipped and logged (`plugin_may_ship`, B364); the rest load as usual.
    /// Each theme ([`Self::with_themes`]) holds them to the same rule.
    pub fn with_plugin_templates(
        plugin_templates: &[(String, PathBuf)],
        template_dirs: &[PathBuf],
        locale: Option<Arc<LocaleService>>,
        metrics: Arc<Metrics>,
    ) -> Result<Self> {
        let mut tera = Self::build_tera(template_dirs, plugin_templates, locale)?;
        let map = SharedMap::default();
        let chains = ChainTable::default();
        let versions = SharedVersions::default();
        Self::register_site_stylesheet(&mut tera, map.clone());
        Self::register_site_stylesheets(&mut tera, map.clone(), chains.clone(), versions.clone());
        Self::register_asset_version(&mut tera, versions.clone());
        Ok(Self {
            tera,
            themes: Vec::new(),
            refused: Vec::new(),
            map,
            chains,
            versions,
            sheets: Default::default(),
            repairs: Default::default(),
            defaults: Self::stock_defaults(),
            applying: tokio::sync::Mutex::new(()),
            applying_waiters: std::sync::atomic::AtomicUsize::new(0),
            suggestion_cache: DashMap::new(),
            metrics,
            render_consumer: RenderTreeConsumer::new(),
            components: Arc::new(Default::default()),
            plugin_templates: plugin_templates.to_vec(),
            own_menus: draws_menus_itself(template_dirs)
                .then(|| super::registry::STOCK.to_string())
                .into_iter()
                .collect(),
        })
    }

    /// Collect every template under `root` as `(absolute_path, tera_name)`.
    ///
    /// The name is the path relative to `root` with forward slashes, which is
    /// exactly the name `Tera::new`'s glob would have produced, so a
    /// single-directory search path loads under identical names to before.
    ///
    /// A missing directory yields nothing rather than an error, which keeps an
    /// optional app overlay directory from being a hard startup failure.
    fn collect_templates(root: &Path) -> Vec<(PathBuf, String)> {
        fn walk(dir: &Path, root: &Path, out: &mut Vec<(PathBuf, String)>) {
            let Ok(entries) = std::fs::read_dir(dir) else {
                return;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, root, out);
                } else if path
                    .extension()
                    .and_then(|e| e.to_str())
                    // .txt covers the plain-text email templates.
                    .is_some_and(|e| e == "html" || e == "txt")
                    && let Ok(rel) = path.strip_prefix(root)
                {
                    let name = rel
                        .components()
                        .map(|c| c.as_os_str().to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("/");
                    out.push((path.clone(), name));
                }
            }
        }

        let mut out = Vec::new();
        walk(root, root, &mut out);
        // read_dir order is filesystem-dependent; sort so template load order
        // (and therefore any name collision within one root) is reproducible.
        out.sort();
        out
    }

    /// Create a theme engine with no templates, for tests only. The server never
    /// falls back to it: a template that does not parse stops startup (B138).
    pub fn empty(metrics: Arc<Metrics>) -> Result<Self> {
        let tera = Tera::default();
        Ok(Self {
            tera,
            themes: Vec::new(),
            refused: Vec::new(),
            map: SharedMap::default(),
            chains: ChainTable::default(),
            versions: SharedVersions::default(),
            sheets: Default::default(),
            repairs: Default::default(),
            defaults: Self::stock_defaults(),
            applying: tokio::sync::Mutex::new(()),
            applying_waiters: std::sync::atomic::AtomicUsize::new(0),
            suggestion_cache: DashMap::new(),
            metrics,
            render_consumer: RenderTreeConsumer::new(),
            components: Arc::new(Default::default()),
            plugin_templates: Vec::new(),
            own_menus: Default::default(),
        })
    }

    /// Register `theme_name()` on `tera`, answering `name`.
    fn register_theme_name(tera: &mut Tera, name: &str) {
        let name = tera::Value::String(name.to_string());
        tera.register_function(
            "theme_name",
            move |_: &std::collections::HashMap<String, tera::Value>| Ok(name.clone()),
        );
    }

    /// Register `site_stylesheet()` and `theme_body_classes()` on `tera`,
    /// each read from the theme map for the site the current render is for,
    /// so no row is read, and empty outside a site's render scope (a render
    /// with no site, an `/admin` page). `site_stylesheet()`: the URL of the
    /// site's sheet (`/_theme/{sha256}.css`, themes part (c)).
    /// `theme_body_classes()`: the classes of its structural options
    /// ([`super::settings::ThemeSettings::body_classes`]).
    fn register_site_stylesheet(tera: &mut Tera, map: SharedMap) {
        fn site_value(
            map: &SharedMap,
            value: fn(&super::choice::ThemeMap, uuid::Uuid) -> String,
        ) -> tera::Result<tera::Value> {
            Ok(tera::Value::String(match current_render_scope() {
                Some(scope) if !scope.admin => value(&read_map(map), scope.tenant),
                _ => String::new(),
            }))
        }
        // The site's uploaded images (`theme::uploads`), each slot null on an
        // `/admin` page and for a site without one.
        let image_map = map.clone();
        tera.register_function(
            "site_images",
            move |_: &std::collections::HashMap<String, tera::Value>| {
                Ok(match current_render_scope() {
                    Some(scope) if !scope.admin => {
                        with_site(&read_map(&image_map), scope.tenant, |entry| {
                            entry.images.printed(&entry.settings)
                        })
                    }
                    _ => tera::Value::Object(tera::Map::new()),
                })
            },
        );
        let sheet_map = map.clone();
        tera.register_function(
            "site_stylesheet",
            move |_: &std::collections::HashMap<String, tera::Value>| {
                site_value(&sheet_map, site_sheet_url)
            },
        );
        tera.register_function(
            "theme_body_classes",
            move |_: &std::collections::HashMap<String, tera::Value>| {
                site_value(&map, |map, tenant| {
                    with_site(map, tenant, |entry| entry.body_class.clone())
                })
            },
        );
    }

    /// Register `site_stylesheets()` and `canvas_stylesheets()` on `tera`.
    ///
    /// `site_stylesheets()`: the sheets `base.html` links for the current
    /// render, by part (`base`, `theme_css`, `chain`, `site`:
    /// [`site_stylesheets`]). `canvas_stylesheets()`: the sheets the
    /// page builder canvas links, those a front end page of the current
    /// render's site links before its components' own, the standard
    /// components' sheet last, whatever page (an `/admin` form) renders it.
    fn register_site_stylesheets(
        tera: &mut Tera,
        map: SharedMap,
        chains: ChainTable,
        versions: SharedVersions,
    ) {
        let (site_map, site_chains) = (map.clone(), chains.clone());
        let site_versions = versions.clone();
        tera.register_function(
            "site_stylesheets",
            move |_: &std::collections::HashMap<String, tera::Value>| {
                let sheets = site_stylesheets(
                    &site_map,
                    &site_chains,
                    &site_versions,
                    current_render_scope(),
                );
                serde_json::to_value(sheets).map_err(|e| tera::Error::msg(e.to_string()))
            },
        );
        tera.register_function(
            "canvas_stylesheets",
            move |_: &std::collections::HashMap<String, tera::Value>| {
                let mut sheets =
                    site_stylesheets(&map, &chains, &versions, current_site_scope()).into_list();
                sheets.push(
                    versions
                        .read()
                        .address(crate::content::page_builder::STANDARD_STYLESHEET),
                );
                Ok(tera::Value::Array(
                    sheets.into_iter().map(tera::Value::String).collect(),
                ))
            },
        );
    }

    /// Register `theme_stylesheets()` and `theme_asset(path=…)` on a theme's
    /// template set: the theme sheets `base.html` links along the `base`
    /// chain, and one of the theme's static files by URL, versioned by its
    /// content hash. On the stock set (`info` is `None`) the first is empty
    /// and the second refuses: the stock theme has no theme static files.
    fn register_theme_assets(
        tera: &mut Tera,
        info: Option<&super::registry::ThemeInfo>,
        versions: SharedVersions,
    ) {
        let sheets: Vec<tera::Value> = info
            .map(chain_stylesheets)
            .unwrap_or_default()
            .into_iter()
            .map(tera::Value::String)
            .collect();
        tera.register_function(
            "theme_stylesheets",
            move |_: &std::collections::HashMap<String, tera::Value>| {
                Ok(tera::Value::Array(sheets.clone()))
            },
        );
        let theme = info.map(|info| info.machine_name.clone());
        tera.register_function(
            "theme_asset",
            move |args: &std::collections::HashMap<String, tera::Value>| {
                let Some(machine_name) = &theme else {
                    return Err(tera::Error::msg(
                        "theme_asset(): the stock theme has no theme static files",
                    ));
                };
                let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
                if !is_asset_path(path) {
                    return Err(tera::Error::msg(format!(
                        "theme_asset(): {path:?} is not a relative path of letters, digits, \
                         '.', '_', '-' and '/'"
                    )));
                }
                Ok(tera::Value::String(theme_asset_url(
                    machine_name,
                    path,
                    &versions,
                )))
            },
        );
    }

    /// Register `asset_version()`: the string a template appends to the
    /// address of a stylesheet or script the install serves (`?v=…`).
    ///
    /// A hash of the content of every static file the install serves, computed
    /// once at start (`theme::asset_version`): it changes when any of them
    /// does, whether or not the kernel's version number did, so a browser
    /// that visited before an upgrade fetches the new files on its next page.
    /// An address written without it still works, but the browser asks the
    /// server about the file on every page (a 304 when nothing changed)
    /// rather than keeping it for a day.
    fn register_asset_version(tera: &mut Tera, versions: SharedVersions) {
        tera.register_function(
            "asset_version",
            move |_: &std::collections::HashMap<String, tera::Value>| {
                Ok(tera::Value::String(versions.read().install().to_string()))
            },
        );
    }

    /// Register custom Tera filters.
    fn register_filters(tera: &mut Tera, locale: Option<Arc<LocaleService>>) {
        // `theme_name()`: the machine name of the theme whose template set is
        // rendering, `stock` here. [`Self::with_themes`] registers it again
        // on each theme's set with that theme's name, so `base.html` links
        // the stock look (`theme.css`) only for the stock theme
        // (docs/design/themes.md, "Stock CSS split").
        Self::register_theme_name(tera, super::registry::STOCK);
        // The engine registers these two again with its own versions.
        Self::register_theme_assets(tera, None, SharedVersions::default());
        Self::register_asset_version(tera, SharedVersions::default());

        // Filter for text format processing: a struct, not a closure, so it
        // can report `is_safe() == true` (its output is sanitized by
        // construction — see `TextFormatFilter`) — needs no `| safe`.
        tera.register_filter("text_format", TextFormatFilter);

        // Filter for formatting Unix timestamps as human-readable dates.
        //
        // Usage:
        //   {{ timestamp | format_date }}                     — in the render's language (`crate::i18n`)
        //   {{ timestamp | format_date(time=true) }}          — the date and the time of day
        //   {{ timestamp | format_date(locale="de") }}       — explicit locale
        //   {{ timestamp | format_date(format="%Y-%m-%d") }} — custom format (overrides locale)
        //
        // A value is a Unix timestamp, or an RFC 3339 string (a `DateTime`
        // serialized into the context).
        tera.register_filter(
            "format_date",
            |value: &tera::Value, args: &std::collections::HashMap<String, tera::Value>| {
                let timestamp = match value {
                    tera::Value::Number(n) => n.as_i64().unwrap_or(0),
                    tera::Value::String(s) => match chrono::DateTime::parse_from_rfc3339(s) {
                        Ok(dt) => dt.timestamp(),
                        Err(_) => return Ok(tera::Value::String(String::new())),
                    },
                    _ => return Ok(tera::Value::String(String::new())),
                };

                // Custom format takes precedence over locale
                let custom_format = args.get("format").and_then(|v| v.as_str());

                let formatted = if let Some(fmt) = custom_format {
                    // Custom strftime format — bypasses locale (user's explicit choice)
                    chrono::DateTime::from_timestamp(timestamp, 0)
                        .map(|dt| dt.format(fmt).to_string())
                        .unwrap_or_else(|| crate::i18n::text("Unknown date", &[]))
                } else {
                    // CLDR-localized formatting with correct month names, in
                    // the language the page renders in unless one is named.
                    let locale = args
                        .get("locale")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                        .or_else(crate::i18n::current_language)
                        .unwrap_or_else(|| "en".to_string());
                    let with_time = args.get("time").and_then(|v| v.as_bool()).unwrap_or(false);
                    chrono::DateTime::from_timestamp(timestamp, 0)
                        .map(|dt| {
                            let date = format_date_localized(&dt, &locale);
                            if with_time {
                                format_date_time_localized(&date, &dt, &locale)
                            } else {
                                date
                            }
                        })
                        .unwrap_or_else(|| crate::i18n::text("Unknown date", &[]))
                };

                Ok(tera::Value::String(formatted))
            },
        );

        // The text of stored markup, for a teaser or summary: tags stripped,
        // character references decoded, whitespace collapsed. The result is
        // plain text, so autoescape escapes it exactly once; printing a stored
        // HTML body through `truncate` alone showed its tags, and a stored
        // `&amp;` as `&amp;` (B123).
        // Usage: {{ body.value | plain_text | truncate(length=200) }}
        tera.register_filter(
            "plain_text",
            |value: &tera::Value, _args: &std::collections::HashMap<String, tera::Value>| {
                Ok(tera::Value::String(
                    value
                        .as_str()
                        .map(crate::content::page_meta::plain_text)
                        .unwrap_or_default(),
                ))
            },
        );

        // Filter for safe HTML output (already filtered)
        tera.register_filter(
            "safe_html",
            |value: &tera::Value, _args: &std::collections::HashMap<String, tera::Value>| {
                // Mark as safe by returning as-is (templates should use |safe after this)
                Ok(value.clone())
            },
        );

        // Filter for rendering Blocks fields (JSON array of Editor.js blocks) to HTML.
        // Usage: {{ item.fields.field_description | render_blocks | safe }}
        //
        // The output goes out under `| safe`, so everything it returns must
        // already be safe. Blocks are structured and `block_render` sanitizes
        // them. A string is not blocks and is not markup: whatever wrote it (a
        // plugin's raw SQL, a config import, a TextLong value) never passed
        // through a sanitizer, so it is escaped and renders as text. Content
        // that is meant to be markup belongs to the `markdown` or `text_format`
        // filter, not this one.
        tera.register_filter(
            "render_blocks",
            |value: &tera::Value, _args: &std::collections::HashMap<String, tera::Value>| {
                if let Some(blocks) = value.as_array() {
                    Ok(tera::Value::String(crate::content::render_blocks(blocks)))
                } else if let Some(s) = value.as_str() {
                    Ok(tera::Value::String(crate::routes::helpers::html_escape(s)))
                } else {
                    Ok(tera::Value::String(String::new()))
                }
            },
        );

        // Filter for rendering Markdown text to sanitized HTML.
        // Usage:
        //   {{ body | markdown | safe }}                — default, no heading rewrite
        //   {{ body | markdown(min_heading=2) | safe }} — rewrite # to ##
        //
        // The `min_heading` parameter rewrites Markdown headings so the minimum
        // level is the specified value. Used by the page builder's TextBlock to
        // prevent rogue H1 tags (page template owns H1).
        tera.register_filter(
            "markdown",
            |value: &tera::Value, args: &std::collections::HashMap<String, tera::Value>| {
                let Some(text) = value.as_str() else {
                    return Ok(tera::Value::String(String::new()));
                };

                let min_heading = args
                    .get("min_heading")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(1) as usize;

                Ok(tera::Value::String(render_markdown(text, min_heading)))
            },
        );

        // `responsive_image`: a `<picture>` of an image through an image set
        // (`services::image_set::picture`), every address a real derivative.
        //
        // Usage:
        //   {{ file | responsive_image(alt="Photo", set="card", sizes="50vw") | safe }}
        //   {{ "/files/2026/12/photo.jpg" | responsive_image(alt="Photo", widths="400,800,1200") | safe }}
        //
        // The value is a resolved file entry (`{path, mime, width, height}`)
        // or a file's address: `/files/<path>` (escaped as an address is) or
        // a bare file store path; any other address is drawn as a plain
        // `<img>`, never rewritten under `/files/styles/`. `set` names an
        // image set (`content` when it names none or one that does not exist);
        // `widths`, the filter's older form, draws those widths in the
        // `content` set's formats through synthesised width styles. `sizes`
        // defaults to `100vw`;
        // `loading="eager"` asks for the image first. Without the image
        // styles plugin the original is drawn alone.
        tera.register_filter(
            "responsive_image",
            |value: &tera::Value, args: &std::collections::HashMap<String, tera::Value>| {
                Ok(tera::Value::String(
                    crate::services::image_set::responsive_image(value, args),
                ))
            },
        );

        // `image_style_url(file=..., style=...)`: the URL of a resolved file
        // entry (`referenced_files`, or a file of `referenced_items`) in an
        // image style, `/files/styles/<style>/<path>`, or the file's own URL
        // when no style is named or the file is not an image. Built from the
        // entry alone, so it costs no query: the style route checks access
        // against the original and makes the derivative on first request.
        tera.register_function(
            "image_style_url",
            |args: &std::collections::HashMap<String, tera::Value>| {
                let Some(file) = args.get("file") else {
                    return Err(tera::Error::msg("image_style_url(): `file` is required"));
                };
                let style = args.get("style").and_then(|v| v.as_str());
                Ok(tera::Value::String(
                    crate::services::image_style::style_url_for_entry(file, style),
                ))
            },
        );

        // Filter for displaying FieldType enum variants as human-readable labels.
        // FieldType serializes as either a string ("Date", "Boolean", "Blocks") or
        // an object ({"Text": {"max_length": null}}). This filter extracts the
        // variant name for display in admin templates.
        // Usage: {{ field.field_type | field_type_label }}
        tera.register_filter(
            "field_type_label",
            |value: &tera::Value, _args: &std::collections::HashMap<String, tera::Value>| {
                if let Some(s) = value.as_str() {
                    // Simple variant: "Date", "Boolean", "TextLong", "Blocks", etc.
                    Ok(tera::Value::String(s.to_string()))
                } else if let Some(obj) = value.as_object() {
                    // Object variant: {"Text": {...}}, {"Compound": {...}}, etc.
                    if let Some(key) = obj.keys().next() {
                        Ok(tera::Value::String(key.clone()))
                    } else {
                        Ok(tera::Value::String("Unknown".to_string()))
                    }
                } else {
                    Ok(tera::Value::String("Unknown".to_string()))
                }
            },
        );

        // `t`: the interface translation function, on every engine whether or
        // not `trovato_locale` is enabled (see `crate::i18n`). Without a locale
        // service it returns the source with its placeholders filled.
        tera.register_function("t", crate::i18n::TranslateFunction::new(locale.clone()));
        tera.register_function(
            "t_message",
            crate::i18n::TranslateMessageFunction::new(locale.clone()),
        );
        tera.register_function(
            "rich_text_strings",
            crate::content::rich_text::StringsFunction::new(locale.clone()),
        );
        // `admin_time(ts)` and `admin_time_text(ts)`: an admin date in the
        // viewer's timezone and language (see `crate::i18n::admin_time_text_for`).
        tera.register_function("admin_time", crate::i18n::AdminTimeFunction);
        tera.register_function("admin_time_text", crate::i18n::AdminTimeTextFunction);
        // `admin_render()`: whether this render is an admin page's (inside the
        // admin shell's translation scope). For a template the front end
        // shares, to fix something on admin pages while leaving front end
        // output exactly as it was.
        tera.register_function(
            "admin_render",
            |_: &std::collections::HashMap<String, tera::Value>| {
                Ok(tera::Value::Bool(
                    crate::i18n::render_scope_language().is_some(),
                ))
            },
        );
        // Marker mode (tests only): every printed value is wrapped so a test
        // can tell interface text that skipped `t` from data.
        if crate::i18n::markers_enabled() {
            tera.set_escape_fn(crate::i18n::marker_escape);
        }

        // Filter for translating interface strings via LocaleService.
        // Usage: {{ "Subscribe" | trans(lang=active_language) }}
        if let Some(locale_service) = locale {
            tera.register_filter(
                "trans",
                move |value: &tera::Value,
                      args: &std::collections::HashMap<String, tera::Value>| {
                    let source = tera::try_get_value!("trans", "value", String, value);
                    let lang = args.get("lang").and_then(|v| v.as_str()).unwrap_or("en");
                    let context = args.get("context").and_then(|v| v.as_str()).unwrap_or("");
                    Ok(tera::Value::String(
                        locale_service.translate(&source, context, lang),
                    ))
                },
            );
        }
    }

    /// The Tera instance of the theme this request renders with: the admin
    /// theme inside [`scope_request`] for an `/admin` path, the site's
    /// theme otherwise, the stock theme outside any render scope, and the
    /// stock theme when the chosen one is not loaded.
    pub fn tera(&self) -> &Tera {
        let name = self.current_theme_name();
        self.themes
            .iter()
            .find(|(info, _)| info.machine_name == name)
            .map(|(_, tera)| tera)
            .unwrap_or(&self.tera)
    }

    /// The breakpoints, gap scale and colour tokens of the theme this request
    /// renders with: what display settings are read against
    /// (`theme::tokens`). The stock tokens for the stock theme.
    pub fn current_tokens(&self) -> super::tokens::ThemeTokens {
        let name = self.current_theme_name();
        self.themes
            .iter()
            .find(|(info, _)| info.machine_name == name)
            .map(|(info, _)| info.schema.tokens.clone())
            .unwrap_or_default()
    }

    /// How wide the page of the theme this request renders with is, and
    /// where its sidebars stand. The stock page for the stock theme; for a
    /// theme not loaded, one as wide as the viewport.
    pub fn current_page_layout(&self) -> super::page_layout::PageLayout {
        let name = self.current_theme_name();
        if name == super::registry::STOCK {
            return super::page_layout::PageLayout::stock();
        }
        self.loaded(&name)
            .map(|info| info.page_layout.clone())
            .unwrap_or_default()
    }

    /// Whether the page template of the theme named `machine_name` draws the
    /// main, footer and account menus itself, whatever tiles there are: one
    /// written before there were tiles for them, or that chooses to. The
    /// tiles for those menus then stand aside
    /// (`services::standard_menus::settle`).
    pub fn theme_draws_its_own_menus(&self, machine_name: &str) -> bool {
        self.own_menus.contains(machine_name)
    }

    /// [`Self::theme_draws_its_own_menus`] for the theme this request renders
    /// with.
    pub fn draws_its_own_menus(&self) -> bool {
        self.theme_draws_its_own_menus(&self.current_theme_name())
    }

    /// The stock theme's Tera instance, whatever theme is active.
    pub fn stock_tera(&self) -> &Tera {
        &self.tera
    }

    /// The machine name of the theme this request renders with.
    pub fn current_theme_name(&self) -> String {
        match current_render_scope() {
            None => super::registry::STOCK.to_string(),
            Some(scope) if scope.admin => self.map().admin.clone(),
            Some(scope) => with_site(&self.map(), scope.tenant, |site| site.theme.clone()),
        }
    }

    /// The regions of the theme `tenant`'s public pages render with: what a
    /// tile may be placed in, and what the page draws. The standard set when
    /// the theme is not loaded.
    pub fn front_regions(&self, tenant: uuid::Uuid) -> Vec<super::regions::Region> {
        let name = with_site(&self.map(), tenant, |site| site.theme.clone());
        self.regions_of(&name)
    }

    /// The regions of the theme named `machine_name`; the standard set for
    /// the stock theme and for a name not loaded.
    pub fn regions_of(&self, machine_name: &str) -> Vec<super::regions::Region> {
        self.loaded(machine_name)
            .map(|info| info.regions.clone())
            .unwrap_or_else(super::regions::standard)
    }

    /// The settings this request renders with: the site's for its theme,
    /// the admin theme's defaults on `/admin`, and the stock theme's
    /// defaults outside any render scope, never the default tenant's.
    pub fn current_settings(&self) -> Arc<super::settings::ThemeSettings> {
        match current_render_scope() {
            None => self.theme_defaults(super::registry::STOCK),
            Some(scope) if scope.admin => {
                let admin = self.map().admin.clone();
                self.theme_defaults(&admin)
            }
            Some(scope) => with_site(&self.map(), scope.tenant, |site| site.settings.clone()),
        }
    }

    /// How many promoted items the default front page lists for this
    /// request: the site's theme decides ([`super::choice::SiteTheme`]),
    /// from the map, with no query; the kernel's ten outside a site.
    pub fn current_front_page_listing(&self) -> i64 {
        match current_render_scope() {
            Some(scope) if !scope.admin => {
                with_site(&self.map(), scope.tenant, |site| site.front_page_listing)
            }
            _ => super::settings::DEFAULT_FRONT_PAGE_LISTING,
        }
    }

    /// The front page signature of the theme this request renders with.
    pub fn current_signature(&self) -> Option<super::settings::Signature> {
        let name = self.current_theme_name();
        self.loaded(&name).and_then(|info| info.schema.signature)
    }

    /// Whether the default front page lifts its lead item out of the list
    /// for this request's theme to draw as a photo; never outside a site.
    pub fn current_lead_photo(&self) -> bool {
        match current_render_scope() {
            Some(scope) if !scope.admin => self.map().site(scope.tenant).lead_photo,
            _ => false,
        }
    }

    /// The theme `tenant` renders with, and its settings for it.
    pub fn site_theme(&self, tenant: uuid::Uuid) -> super::choice::SiteTheme {
        self.map().site(tenant).clone()
    }

    /// A theme's default settings; the stock theme's for a name not loaded.
    pub fn theme_defaults(&self, machine_name: &str) -> Arc<super::settings::ThemeSettings> {
        self.defaults
            .get(machine_name)
            .or_else(|| self.defaults.get(super::registry::STOCK))
            .cloned()
            .unwrap_or_else(|| Arc::new(super::settings::ThemeSettings::kernel_defaults()))
    }

    fn stock_defaults() -> std::collections::HashMap<String, Arc<super::settings::ThemeSettings>> {
        let stock = super::registry::ThemeInfo::stock();
        std::collections::HashMap::from([(stock.machine_name, Arc::new(stock.schema.defaults))])
    }

    /// Every theme: the stock theme first, then the deployment's.
    pub fn themes(&self) -> Vec<super::registry::ThemeInfo> {
        let mut all = vec![super::registry::ThemeInfo::stock()];
        all.extend(self.themes.iter().map(|(info, _)| info.clone()));
        all
    }

    /// One theme by machine name.
    pub fn theme(&self, machine_name: &str) -> Option<super::registry::ThemeInfo> {
        if machine_name == super::registry::STOCK {
            return Some(super::registry::ThemeInfo::stock());
        }
        self.loaded(machine_name).cloned()
    }

    /// A deployment theme by machine name, borrowed.
    fn loaded(&self, machine_name: &str) -> Option<&super::registry::ThemeInfo> {
        self.themes
            .iter()
            .map(|(info, _)| info)
            .find(|info| info.machine_name == machine_name)
    }

    /// The `static/` directories a deployment theme's files are served from,
    /// along its `base` chain, lowest precedence first; `None` for the stock
    /// theme and for a theme that is not loaded. Looked up without copying
    /// any theme, as every theme static file request asks.
    pub fn theme_static_dirs(&self, machine_name: &str) -> Option<Vec<std::path::PathBuf>> {
        self.loaded(machine_name)
            .filter(|info| info.dir.is_some())
            .map(super::registry::ThemeInfo::chain_static_dirs)
    }

    /// The engine writing `versions` on the static addresses of its pages,
    /// and those of its own themes' files beside them, whichever it was given
    /// first. The kernel's version number stands in until it is given them.
    pub fn with_asset_versions(self, versions: AssetVersions) -> Self {
        self.versions.write().merge(versions);
        self
    }

    /// Whether `version` is what `asset_version()` returns: the version of
    /// the install's own static files.
    pub fn is_asset_version(&self, version: &str) -> bool {
        self.versions.read().install() == version
    }

    /// One version of every static address this engine writes, which any of
    /// their files changes.
    pub fn all_assets_version(&self) -> String {
        self.versions.read().all().to_string()
    }

    /// `address` (`/static/…`) with the version of the file it names
    /// ([`AssetVersions::address`]), for the addresses Rust writes.
    pub fn asset_address(&self, address: &str) -> String {
        self.versions.read().address(address)
    }

    /// The default tenant's theme and the admin theme in use.
    pub fn active(&self) -> ActiveThemes {
        let map = self.map();
        ActiveThemes {
            default: map
                .site(crate::models::tenant::DEFAULT_TENANT_ID)
                .theme
                .clone(),
            admin: map.admin.clone(),
        }
    }

    /// The per site theme map in use.
    pub fn map(&self) -> Arc<super::choice::ThemeMap> {
        read_map(&self.map)
    }

    /// The compiled per site stylesheets in memory.
    pub fn sheets(&self) -> &super::sheet::SheetCache {
        &self.sheets
    }

    /// What `/_theme/{requested}.css` answers on `tenant`'s host: the site's
    /// own current sheet, whatever was asked (themes part (c)).
    pub fn serve_sheet(&self, tenant: uuid::Uuid, requested: &str) -> super::sheet::Answer {
        let map = self.map();
        let site = map.site(tenant);
        let mut answer = super::sheet::answer(
            &self.sheets,
            tenant,
            &site.theme,
            &site.settings,
            site.palette.as_deref(),
            site.code,
            &site.sheet,
            requested,
        );
        if let Some(store) = &answer.store
            && !self.repairs.lock().insert((tenant, store.sha256.clone()))
        {
            answer.store = None;
        }
        answer
    }

    /// A repair [`Self::serve_sheet`] asked for did not land: the next
    /// request for the sheet asks again.
    pub fn repair_failed(&self, tenant: uuid::Uuid, sha256: &str) {
        self.repairs.lock().remove(&(tenant, sha256.to_string()));
    }

    /// Replace the per site theme map.
    pub(crate) fn set_map(&self, map: super::choice::ThemeMap) {
        let map = Arc::new(map);
        match self.map.write() {
            Ok(mut guard) => *guard = map,
            Err(poisoned) => *poisoned.into_inner() = map,
        }
        self.suggestion_cache.clear();
        // The new map says afresh which rows need repairing.
        self.repairs.lock().clear();
    }

    /// The lock that orders reading or storing the theme choice with applying
    /// it; see the `applying` field.
    pub(crate) async fn lock_applying(&self) -> tokio::sync::MutexGuard<'_, ()> {
        use std::sync::atomic::Ordering;
        if let Ok(guard) = self.applying.try_lock() {
            return guard;
        }
        // Counted down on drop, so a caller dropped while it waits is not
        // counted forever.
        struct Waiting<'a>(&'a std::sync::atomic::AtomicUsize);
        impl Drop for Waiting<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, Ordering::SeqCst);
            }
        }
        self.applying_waiters.fetch_add(1, Ordering::SeqCst);
        let _waiting = Waiting(&self.applying_waiters);
        self.applying.lock().await
    }

    /// How many reloads and saves are waiting to read or store the theme
    /// choice while another one applies it: a test's signal that a save is
    /// held behind a reload, which no timing can give.
    pub fn waiting_to_apply(&self) -> usize {
        self.applying_waiters
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Switch the default tenant's theme and the admin theme. A name that is
    /// not a loaded theme is the stock theme. Every other site keeps its
    /// entry.
    pub fn set_active(&self, active: ActiveThemes) {
        let known = |name: &str| {
            if self
                .themes
                .iter()
                .any(|(info, _)| info.machine_name == name)
            {
                name.to_string()
            } else {
                super::registry::STOCK.to_string()
            }
        };
        let default = known(&active.default);
        let mut map = (*self.map()).clone();
        map.admin = known(&active.admin);
        let tenant = crate::models::tenant::DEFAULT_TENANT_ID;
        let entry = match map.sites.get(&tenant) {
            Some(entry) if entry.theme == default => entry.clone(),
            _ => {
                let stock = super::settings::ThemeSchema::default();
                let schema = self.loaded(&default).map_or(&stock, |info| &info.schema);
                super::choice::SiteTheme::compiled(
                    default.clone(),
                    self.theme_defaults(&default),
                    schema,
                )
            }
        };
        map.sites.insert(tenant, entry);
        self.set_map(map);
    }

    /// Load each of `themes` (the stock theme is skipped) as `base_dirs`
    /// with the theme's `templates/` laid over them, so a template the theme
    /// does not provide is the stock one.
    ///
    /// A theme whose templates do not load is refused (B138): logged once at
    /// `error`, with each file that does not parse and Tera's message, and
    /// kept in [`Self::refused_themes`] so the appearance screen can say why it
    /// cannot be activated. It is never active; the site keeps the stock theme
    /// for it.
    pub fn with_themes(
        mut self,
        themes: Vec<super::registry::ThemeInfo>,
        base_dirs: &[PathBuf],
        locale: Option<Arc<LocaleService>>,
    ) -> Self {
        for info in themes {
            if info.templates_dir().is_none() {
                continue;
            }
            // The theme's templates over its bases', over stock.
            let mut dirs = base_dirs.to_vec();
            dirs.extend(info.chain_templates_dirs());
            match Self::build_tera(&dirs, &self.plugin_templates, locale.clone()) {
                Ok(mut tera) => {
                    if draws_menus_itself(&dirs) {
                        self.own_menus.insert(info.machine_name.clone());
                    }
                    Self::register_theme_name(&mut tera, &info.machine_name);
                    self.versions.write().add_own(
                        &format!("/static/themes/{}", info.machine_name),
                        &theme_file_hashes(&info),
                    );
                    Self::register_theme_assets(&mut tera, Some(&info), self.versions.clone());
                    Self::register_asset_version(&mut tera, self.versions.clone());
                    Self::register_site_stylesheet(&mut tera, self.map.clone());
                    Self::register_site_stylesheets(
                        &mut tera,
                        self.map.clone(),
                        self.chains.clone(),
                        self.versions.clone(),
                    );
                    match self.chains.write() {
                        Ok(mut table) => {
                            table.insert(info.machine_name.clone(), chain_stylesheets(&info))
                        }
                        Err(poisoned) => poisoned
                            .into_inner()
                            .insert(info.machine_name.clone(), chain_stylesheets(&info)),
                    };
                    self.defaults.insert(
                        info.machine_name.clone(),
                        Arc::new(info.schema.defaults.clone()),
                    );
                    self.themes.push((info, tera));
                }
                Err(e) => {
                    tracing::error!(
                        theme = %info.machine_name,
                        error = %e,
                        "a theme's templates do not load; the theme is refused and cannot be activated"
                    );
                    let reason = match (e.downcast_ref::<TemplateParseError>(), info.dir.as_ref()) {
                        (Some(parse), Some(dir)) => parse.relative_to(dir),
                        _ => e.to_string(),
                    };
                    self.refused.push((info, reason));
                }
            }
        }
        self
    }

    /// Add themes refused at discovery (`registry::discover_with_refusals`):
    /// listed with the reason, never active.
    pub fn with_refused(mut self, refused: Vec<(super::registry::ThemeInfo, String)>) -> Self {
        self.refused.extend(refused);
        self
    }

    /// The deployment's themes that were refused, because their templates
    /// do not load or at discovery, each with the reason.
    pub fn refused_themes(&self) -> &[(super::registry::ThemeInfo, String)] {
        &self.refused
    }

    /// Why `machine_name` cannot be activated, if it is a refused theme.
    pub fn refusal(&self, machine_name: &str) -> Option<&str> {
        self.refused
            .iter()
            .find(|(info, _)| info.machine_name == machine_name)
            .map(|(_, reason)| reason.as_str())
    }

    /// Get a mutable reference to Tera (for adding templates at runtime).
    pub fn tera_mut(&mut self) -> &mut Tera {
        &mut self.tera
    }

    /// Whether the active templates hold `name` (a theme's or the stock
    /// one), looked up directly: no suggestion cache, so a template that is
    /// usually absent costs no cache miss.
    pub fn has_template(&self, name: &str) -> bool {
        self.tera().get_template(name).is_ok()
    }

    /// Resolve the best template from a list of suggestions.
    ///
    /// Templates are tried in order; the first one that exists is returned.
    /// Results are cached for performance.
    ///
    /// Example suggestions: `["item--blog--123", "item--blog", "item"]`
    pub fn resolve_template(&self, suggestions: &[&str]) -> Option<String> {
        if suggestions.is_empty() {
            return None;
        }

        // Build cache key from suggestions, per theme: two themes may resolve
        // the same suggestions to different templates.
        let cache_key = format!("{}|{}", self.current_theme_name(), suggestions.join("|"));

        // Check cache first
        if let Some(cached) = self.metrics.cache_lookup(
            CacheName::TemplateSuggestion,
            self.suggestion_cache.get(&cache_key).map(|c| c.clone()),
        ) {
            return Some(cached);
        }

        // Find first template that exists
        for suggestion in suggestions {
            let template_name = format!("{suggestion}.html");
            if self.tera().get_template(&template_name).is_ok() {
                self.suggestion_cache
                    .insert(cache_key, template_name.clone());
                return Some(template_name);
            }

            // Also try without .html extension (in case suggestion already has it)
            if self.tera().get_template(suggestion).is_ok() {
                let name = (*suggestion).to_string();
                self.suggestion_cache.insert(cache_key, name.clone());
                return Some(name);
            }
        }

        // Cache miss - no template found
        // Don't cache negative results to allow hot-reload
        None
    }

    /// Template suggestions for an item, most specific first: at each level
    /// a theme's `elements/item*` override, then the stock `lens/full*`
    /// template ([`crate::display::item_template_suggestions`]).
    pub fn item_suggestions(item: &Item) -> Vec<String> {
        crate::display::item_template_suggestions(&item.item_type, item.id)
    }

    /// Render a RenderElement tree to HTML.
    pub fn render_element(
        &self,
        element: &RenderElement,
        context: &mut tera::Context,
    ) -> Result<String> {
        crate::telemetry::render("element", || {
            self.render_consumer.render(self.tera(), element, context)
        })
    }

    /// A plugin's output as page HTML: a render tree (a JSON object with
    /// `#type`, what the SDK's `render` builders produce) drawn through
    /// [`Self::render_element`], anything else returned as it is.
    ///
    /// Used for a themed `tap_page` body and for `tap_item_view` output, which
    /// before this showed a render tree as its JSON text. A tree that fails to
    /// render is logged and left out rather than shown as JSON.
    pub fn render_plugin_output(&self, raw: &str) -> String {
        let trimmed = raw.trim();
        if !trimmed.starts_with('{') {
            return raw.to_string();
        }
        let Ok(element) = serde_json::from_str::<RenderElement>(trimmed) else {
            return raw.to_string();
        };
        match self.render_element(&element, &mut tera::Context::new()) {
            Ok(html) => html,
            Err(e) => {
                tracing::warn!(error = %e, "failed to render a plugin's render tree");
                String::new()
            }
        }
    }

    /// A plugin's `tap_item_view` output as page HTML: a render tree drawn as
    /// [`Self::render_plugin_output`] draws it, and anything else, which is a
    /// string of HTML, cleaned by [`crate::display::plugin_output::sanitize`]
    /// (`Policy::Display`, JSON-LD reprinted) so no string answer puts a
    /// script, a form, a style or an event handler on an item page. A render
    /// tree is drawn as it always was (`docs/design/display.md`, "Plugin view
    /// output"), under the render element rules, not `Policy::Display`.
    pub fn render_view_output(&self, raw: &str) -> String {
        let trimmed = raw.trim();
        if trimmed.starts_with('{')
            && let Ok(element) = serde_json::from_str::<RenderElement>(trimmed)
        {
            return match self.render_element(&element, &mut tera::Context::new()) {
                Ok(html) => html,
                Err(e) => {
                    tracing::warn!(error = %e, "failed to render a plugin's render tree");
                    String::new()
                }
            };
        }
        if trimmed.is_empty() {
            return String::new();
        }
        crate::display::plugin_output::sanitize(raw)
    }

    /// Render an item using template suggestions.
    pub fn render_item(&self, item: &Item, element: &RenderElement) -> Result<String> {
        crate::telemetry::render("item", || self.render_item_inner(item, element))
    }

    fn render_item_inner(&self, item: &Item, element: &RenderElement) -> Result<String> {
        let suggestions = Self::item_suggestions(item);
        let suggestion_refs: Vec<&str> = suggestions.iter().map(|s| s.as_str()).collect();

        let template = self
            .resolve_template(&suggestion_refs)
            .unwrap_or_else(|| "lens/full.html".to_string());

        let mut context = tera::Context::new();
        context.insert("item", item);
        context.insert("element", element);

        // Render children first, then the wrapper template
        let children_html = self.render_element(element, &mut context)?;
        context.insert("children", &children_html);
        // The `lens/full*` templates walk a display tree: here it is the one
        // the element drew, a stacked lens holding it as its only part.
        context.insert(
            "display",
            &serde_json::json!({
                "lens": {
                    "lens": crate::display::lens::FULL,
                    "layout": "stack",
                    "regions": [{
                        "name": "body",
                        "items": [{ "kind": "field", "field": { "html": children_html } }],
                    }],
                },
            }),
        );
        context.insert("plugin_output", "");

        self.tera()
            .render(&template, &context)
            .context("failed to render item template")
    }

    /// Render a form to HTML.
    pub fn render_form(&self, form: &Form) -> Result<String> {
        self.render_form_with_errors(form, &[])
    }

    /// Render a form to HTML with validation errors.
    ///
    /// Field-level errors (those with `field: Some(name)`) are passed to
    /// individual element templates as `field_error`, enabling `aria-describedby`
    /// and `aria-invalid` attributes for accessibility.
    ///
    /// A form whose action is an `/admin` address is an admin form: it renders
    /// through `admin/form/*.html` where one exists, the templates that draw
    /// every admin field with the same macros the hand written admin forms use
    /// (`admin/macros/form.html`), so the two cannot differ. Any other form
    /// renders through `form/*.html`, unchanged.
    pub fn render_form_with_errors(
        &self,
        form: &Form,
        errors: &[crate::form::ValidationError],
    ) -> Result<String> {
        use std::collections::HashMap;

        let admin = Self::is_admin_path(&form.action);
        let mut context = tera::Context::new();
        context.insert("form", &Self::marked_form(form));
        context.insert("errors", errors);
        let libraries: Vec<serde_json::Value> = crate::form::assets::libraries_for(form)
            .into_iter()
            .map(|library| library.addressed(|address| self.asset_address(address)))
            .collect();
        context.insert("libraries", &libraries);

        // Build field→error lookup for per-element error rendering
        let field_errors: HashMap<&str, &str> = errors
            .iter()
            .filter_map(|e| e.field.as_deref().map(|f| (f, e.message.as_str())))
            .collect();

        // Render form elements with field errors
        let elements_html =
            self.render_form_elements_with_errors(form, &field_errors, admin, &mut context)?;
        context.insert("elements", &elements_html);

        let template = if admin {
            self.resolve_template(&["admin/form/form", "form/form"])
        } else {
            self.resolve_template(&["form/form"])
        }
        .unwrap_or_else(|| "form/form.html".to_string());

        self.tera()
            .render(&template, &context)
            .context("failed to render form template")
    }

    /// Render one form element outside its form, as an AJAX response
    /// inserts it (the next value of a multi value field). `admin` is whether
    /// the form it joins is an admin form.
    pub fn render_form_element_html(
        &self,
        name: &str,
        element: &crate::form::FormElement,
        admin: bool,
    ) -> Result<String> {
        let empty = std::collections::HashMap::new();
        self.render_form_element(name, element, &empty, admin, &mut tera::Context::new())
    }

    /// Render form elements to HTML.
    fn render_form_elements(&self, form: &Form, context: &mut tera::Context) -> Result<String> {
        let empty = std::collections::HashMap::new();
        let admin = Self::is_admin_path(&form.action);
        self.render_form_elements_with_errors(form, &empty, admin, context)
    }

    /// Render form elements to HTML, passing per-field errors to each element template.
    fn render_form_elements_with_errors(
        &self,
        form: &Form,
        field_errors: &std::collections::HashMap<&str, &str>,
        admin: bool,
        context: &mut tera::Context,
    ) -> Result<String> {
        use std::fmt::Write;
        let mut html = String::new();

        // Sort elements by weight
        let mut elements: Vec<_> = form.elements.iter().collect();
        elements.sort_by_key(|(_, el)| el.weight);

        for (name, element) in elements {
            let element_html =
                self.render_form_element(name, element, field_errors, admin, context)?;
            // Infallible: write!() to String is infallible
            #[allow(clippy::unwrap_used)]
            write!(html, "{element_html}").unwrap();
        }

        Ok(html)
    }

    /// The form as its templates see it. In marker mode (tests only) the
    /// interface words a form's builder wrote in Rust (title, description)
    /// carry [`crate::i18n::MARK_BUILT`], which `t` drops: one printed
    /// without `t` keeps it, and the untranslated-string test finds it.
    fn marked_form(form: &Form) -> std::borrow::Cow<'_, Form> {
        if !crate::i18n::markers_enabled() {
            return std::borrow::Cow::Borrowed(form);
        }
        let mut form = form.clone();
        let mark = crate::i18n::mark_built;
        form.title = form.title.as_deref().map(mark);
        form.description = form.description.as_deref().map(mark);
        std::borrow::Cow::Owned(form)
    }

    /// The element as its template sees it: in marker mode, its title,
    /// description, placeholder, button text and option labels carry
    /// [`crate::i18n::MARK_BUILT`] (see [`Self::marked_form`]). Option labels
    /// an element says are site data (`data_options`) are left unmarked: the
    /// templates print them as they are.
    fn marked_element(
        element: &crate::form::FormElement,
    ) -> std::borrow::Cow<'_, crate::form::FormElement> {
        use crate::form::ElementType;
        // A scripted widget, and the container that holds a field's several
        // values, are titled with a content type's field label: the site's
        // data, which their templates print as it is.
        if !crate::i18n::markers_enabled()
            || matches!(
                element.element_type,
                ElementType::Widget { .. } | ElementType::Container
            )
        {
            return std::borrow::Cow::Borrowed(element);
        }
        let mark = crate::i18n::mark_built;
        let mut element = element.clone();
        element.title = element.title.as_deref().map(mark);
        element.description = element.description.as_deref().map(mark);
        element.placeholder = element.placeholder.as_deref().map(mark);
        if let Some(note) = &mut element.note {
            note.text = note.text.as_deref().map(mark);
        }
        match &mut element.element_type {
            ElementType::Submit { value } => *value = mark(value),
            ElementType::Select { options, .. }
            | ElementType::Checkboxes { options }
            | ElementType::Radio { options }
                if !element.data_options =>
            {
                for (_, label) in options.iter_mut() {
                    *label = mark(label);
                }
            }
            _ => {}
        }
        std::borrow::Cow::Owned(element)
    }

    /// `element`, the titled container `name`, as a group for assistive
    /// technology: named by its title, which has the id `label`, and described by
    /// its help text and its note, where it has a note, and by what is wrong with it.
    /// A control in it that has no label of its own, a
    /// place of a repeating field, is named by the title too, and each is
    /// described by the group's `error` unless it has one of its own.
    fn group(
        element: &crate::form::FormElement,
        name: &str,
        label: &str,
        error: Option<&str>,
        field_errors: &std::collections::HashMap<&str, &str>,
    ) -> crate::form::FormElement {
        use crate::form::ElementType;
        let described = format!("error-{name}");
        let mut group = element
            .clone()
            .attribute("role", "group")
            .attribute("aria-labelledby", label);
        let noted = element.note.as_ref();
        let help = noted.filter(|_| element.description.is_some());
        let by: Vec<String> = help
            .map(|_| format!("description-{name}"))
            .into_iter()
            .chain(noted.map(|note| note.id.clone()))
            .chain(error.map(|_| described.clone()))
            .collect();
        if !by.is_empty() {
            group = group.attribute("aria-describedby", by.join(" "));
        }
        for (child_name, child) in &mut group.children {
            if matches!(
                child.element_type,
                ElementType::Hidden | ElementType::Markup { .. } | ElementType::Container
            ) {
                continue;
            }
            let mut control = child.clone();
            if control.title.is_none() {
                control = control.attribute("aria-labelledby", label);
            }
            // One with words of its own prints the attribute for them.
            let own = field_errors.contains_key(child_name.as_str())
                || control.description.is_some()
                || control.unit.is_some();
            if error.is_some() && !own {
                control = control
                    .attribute("aria-describedby", described.as_str())
                    .attribute("aria-invalid", "true");
            }
            *child = control;
        }
        group
    }

    /// Render a single form element to HTML.
    fn render_form_element(
        &self,
        name: &str,
        element: &crate::form::FormElement,
        field_errors: &std::collections::HashMap<&str, &str>,
        admin: bool,
        context: &mut tera::Context,
    ) -> Result<String> {
        use crate::form::ElementType;

        let field_error = field_errors.get(name).copied();
        // A container with a title is a group of controls named by it.
        let title_id = (matches!(element.element_type, ElementType::Container)
            && element.title.is_some())
        .then(|| format!("label-{name}"));
        let grouped = title_id
            .as_ref()
            .map(|label| Self::group(element, name, label, field_error, field_errors));
        let element = grouped.as_ref().unwrap_or(element);

        let widget_template;
        let template_name = match &element.element_type {
            ElementType::Widget { widget } => {
                widget_template = format!("form/widget--{widget}.html");
                widget_template.as_str()
            }
            ElementType::Input { .. } => "form/input.html",
            ElementType::Textfield { .. } => "form/textfield.html",
            ElementType::Textarea { .. } => "form/textarea.html",
            ElementType::Select { .. } => "form/select.html",
            ElementType::Checkbox => "form/checkbox.html",
            ElementType::Checkboxes { .. } => "form/checkboxes.html",
            ElementType::Radio { .. } => "form/radio.html",
            ElementType::Hidden => "form/hidden.html",
            ElementType::Password => "form/password.html",
            ElementType::File => "form/file.html",
            ElementType::Submit { .. } => "form/submit.html",
            ElementType::Fieldset { .. } => "form/fieldset.html",
            ElementType::Markup { .. } => "form/markup.html",
            ElementType::Container => "form/container.html",
            ElementType::HumanCheck { .. } => "form/human_check.html",
        };
        // An admin form's element: its admin template when there is one.
        let admin_template = admin
            .then(|| format!("admin/{template_name}"))
            .filter(|t| self.tera().get_template(t).is_ok());
        let template_name = admin_template.as_deref().unwrap_or(template_name);

        // Build element context
        let mut el_context = context.clone();
        el_context.insert("name", name);
        el_context.insert("element", &Self::marked_element(element));

        if let Some(title_id) = &title_id {
            el_context.insert("title_id", title_id);
        }

        // Pass per-field error for aria-describedby and aria-invalid
        if let Some(error_msg) = field_error {
            el_context.insert("field_error", error_msg);
        }

        // Render children for container types
        if !element.children.is_empty() {
            let children_html = self.render_form_children(element, field_errors, admin, context)?;
            el_context.insert("children", &children_html);
        }

        self.tera()
            .render(template_name, &el_context)
            .with_context(|| format!("failed to render form element: {name}"))
    }

    /// Render form element children.
    fn render_form_children(
        &self,
        element: &crate::form::FormElement,
        field_errors: &std::collections::HashMap<&str, &str>,
        admin: bool,
        context: &mut tera::Context,
    ) -> Result<String> {
        use std::fmt::Write;
        let mut html = String::new();

        let mut children: Vec<_> = element.children.iter().collect();
        children.sort_by_key(|(_, el)| el.weight);

        for (name, child) in children {
            // A field wrapped for `visible_when` is a child, and its error is
            // still its own.
            let child_html = self.render_form_element(name, child, field_errors, admin, context)?;
            // Infallible: write!() to String is infallible
            #[allow(clippy::unwrap_used)]
            write!(html, "{child_html}").unwrap();
        }

        Ok(html)
    }

    /// Check if a path is an admin path.
    ///
    /// Admin paths use a different template set (page--admin.html vs page.html).
    pub fn is_admin_path(path: &str) -> bool {
        path.starts_with("/admin")
    }

    /// Get page template suggestions based on path.
    pub fn page_suggestions(path: &str) -> Vec<String> {
        let mut suggestions = Vec::new();

        // Convert path to template suggestion
        // /admin/structure/types -> page--admin--structure--types
        let normalized = path.trim_start_matches('/').replace('/', "--");
        if !normalized.is_empty() {
            suggestions.push(format!("page--{normalized}"));
        }

        // Add admin base if it's an admin path
        if Self::is_admin_path(path) {
            suggestions.push("page--admin".to_string());
        }

        suggestions.push("page".to_string());

        suggestions
    }

    /// Render a full page with content.
    pub fn render_page(
        &self,
        path: &str,
        title: &str,
        content: &str,
        context: &mut tera::Context,
    ) -> Result<String> {
        let suggestions = Self::page_suggestions(path);
        let suggestion_refs: Vec<&str> = suggestions.iter().map(|s| s.as_str()).collect();

        let template = self
            .resolve_template(&suggestion_refs)
            .unwrap_or_else(|| "page.html".to_string());

        context.insert("title", title);
        context.insert("content", content);
        context.insert("path", path);
        context.insert("is_admin", &Self::is_admin_path(path));

        crate::telemetry::render("page", || {
            self.tera()
                .render(&template, context)
                .context("failed to render page template")
        })
    }

    /// Use `components` as the page builder registry, after checking that
    /// every component's template is on this engine's search path.
    ///
    /// A component whose template no directory supplies is an error naming the
    /// component, its source and the template, so the server refuses to start
    /// rather than drop the component from every page that uses it.
    pub fn with_components(
        mut self,
        components: Arc<crate::content::page_builder_components::ComponentRegistry>,
    ) -> Result<Self> {
        components.check_templates(|name| self.tera.get_template(name).is_ok())?;
        self.components = components;
        Ok(self)
    }

    /// The page builder component registry this engine renders with.
    pub fn components(&self) -> &Arc<crate::content::page_builder_components::ComponentRegistry> {
        &self.components
    }

    /// Render a Puck page builder JSON value to HTML.
    ///
    /// Parses the Puck JSON, renders each component through the template its
    /// registry definition names, sanitizes each with Ammonia, and validates
    /// heading hierarchy. `references` holds what the page's reference fields
    /// resolved to for this viewer (empty if it has none; see
    /// `routes::helpers::render_page_builder_field`).
    ///
    /// A component that cannot be drawn hides only itself; `may_edit` (the
    /// viewer may compose layouts) shows a placeholder naming it instead.
    ///
    /// Call this from route handlers before passing content to Tera context.
    /// The rendered HTML string can then be output with `| safe` in templates,
    /// and the stylesheets linked in the page head.
    pub fn render_page_builder_content(
        &self,
        page_json: &serde_json::Value,
        references: &crate::content::page_builder::ResolvedReferences,
        may_edit: bool,
    ) -> Result<crate::content::page_builder::RenderedPage> {
        let page: crate::content::page_builder::PuckPage =
            serde_json::from_value(page_json.clone())
                .context("failed to parse page builder JSON")?;
        crate::content::page_builder::render_puck_page(
            &page,
            self.tera(),
            &self.components,
            references,
            may_edit,
        )
    }

    /// [`Self::render_page_builder_content`] for the editor's canvas: the
    /// top level components' zones drawn as empty slots
    /// (`content::page_builder::render_puck_preview`).
    pub fn render_page_builder_preview(
        &self,
        page_json: &serde_json::Value,
        references: &crate::content::page_builder::ResolvedReferences,
        may_edit: bool,
    ) -> Result<crate::content::page_builder::RenderedPage> {
        let page: crate::content::page_builder::PuckPage =
            serde_json::from_value(page_json.clone())
                .context("failed to parse page builder JSON")?;
        crate::content::page_builder::render_puck_preview(
            &page,
            self.tera(),
            &self.components,
            references,
            may_edit,
        )
    }

    /// Clear the suggestion cache (useful for development hot-reload).
    pub fn clear_cache(&self) {
        self.suggestion_cache.clear();
    }

    /// Reload templates from disk.
    pub fn reload(&mut self) -> Result<()> {
        self.tera
            .full_reload()
            .context("failed to reload templates")?;
        for (_, tera) in &mut self.themes {
            tera.full_reload()
                .context("failed to reload a theme's templates")?;
        }
        self.clear_cache();
        Ok(())
    }
}

impl std::fmt::Debug for ThemeEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ThemeEngine")
            .field("template_count", &self.tera.get_template_names().count())
            .field("cache_size", &self.suggestion_cache.len())
            .finish()
    }
}

/// Wrap ThemeEngine in Arc for sharing across handlers.
pub type SharedThemeEngine = Arc<ThemeEngine>;

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// `theme_asset()` takes only a path the static route serves: one with
    /// `..` anywhere, even inside a file name, it refuses to read.
    #[test]
    fn theme_asset_takes_only_a_path_the_static_route_serves() {
        for good in ["img/logo.svg", "css/keel.css", "a/b-c_d.1.png"] {
            assert!(is_asset_path(good), "{good}");
        }
        for bad in [
            "",
            "/img/logo.svg",
            "../x.css",
            "img/../x.css",
            "img/logo..old.svg",
            "img//logo.svg",
            "./img/logo.svg",
            "img/logo svg",
            "img/a\"b.css",
        ] {
            assert!(!is_asset_path(bad), "{bad}");
        }
    }

    /// A select, radio set or checkbox set with no default renders, with
    /// nothing chosen: `default_value` is left out of the serialized element
    /// when it is `None`, and the templates must not compare a missing value.
    #[test]
    fn a_plugins_render_tree_is_drawn_and_its_html_left_alone() {
        let templates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates");
        let engine = ThemeEngine::new(&[templates], None, Default::default()).unwrap();

        let tree = r##"{"#type":"markup","#tag":"p","#value":"<b>hi</b>"}"##;
        let html = engine.render_plugin_output(tree);
        assert!(!html.contains("#type"), "drawn, not shown as JSON: {html}");
        assert!(html.contains("&lt;b&gt;hi&lt;/b&gt;"), "{html}");

        for raw in ["<p>plain</p>", r#"{"no_type": 1}"#, "{not json", ""] {
            assert_eq!(engine.render_plugin_output(raw), raw, "left alone: {raw}");
        }
    }

    #[test]
    fn a_choice_element_without_a_default_renders() {
        use crate::form::{Form, FormElement};
        let templates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates");
        let engine = ThemeEngine::new(&[templates], None, Default::default()).unwrap();
        let options = || vec![("a".to_string(), "A".to_string())];
        let form = Form::new("probe")
            .element("pick", FormElement::select(options()))
            .element("one", FormElement::radio(options()))
            .element("many", FormElement::checkboxes(options()));
        let html = engine.render_form(&form).unwrap();
        assert!(html.contains(r#"<option value="a">A</option>"#), "{html}");
        assert!(!html.contains("selected"), "{html}");
        assert!(!html.contains("checked"), "{html}");
    }

    /// A human check description with no attributes is valid, and its widget
    /// renders as a bare `div` with the script beside it.
    #[test]
    fn a_human_check_widget_without_attributes_renders() {
        use crate::form::{Form, FormElement};
        use trovato_sdk::types::{HumanCheckCsp, HumanCheckDescription, HumanCheckElement};
        let templates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates");
        let engine = ThemeEngine::new(&[templates], None, Default::default()).unwrap();
        let widget = crate::services::human_check::validate(HumanCheckDescription {
            script: "https://challenges.example.com/api.js".to_string(),
            element: HumanCheckElement {
                tag: "div".to_string(),
                attributes: Default::default(),
            },
            token_field: "challenge-token".to_string(),
            csp: HumanCheckCsp::default(),
        })
        .unwrap();
        let form = Form::new("probe")
            .element("human_check", FormElement::human_check(Some(&widget)))
            .element("op", FormElement::submit("Send"));
        let html = engine.render_form(&form).unwrap();
        assert!(html.contains("<div></div>"), "{html}");
        assert!(
            html.contains(
                r#"<script src="https://challenges.example.com/api.js" async defer></script>"#
            ),
            "{html}"
        );
    }

    /// A browser reads the first `aria-describedby` of a control alone, so the box of a
    /// reference has one that names all there is to say of it.
    #[test]
    fn a_reference_with_an_error_is_described_once() {
        use crate::form::{FormElement, ValidationError};
        let templates = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates");
        let engine = ThemeEngine::new(&[templates], None, Default::default()).unwrap();
        let reference = |title: &str| FormElement::widget("record_reference").title(title);
        let form = Form::new("probe")
            .element("near", reference("Near").description("Where it is"))
            .element(
                "far",
                FormElement::container()
                    .title("Far")
                    .child("far[0]", FormElement::widget("record_reference")),
            );
        let errors = ["near", "far"].map(|name| ValidationError::field(name, "No such item."));
        let html = engine.render_form_with_errors(&form, &errors).unwrap();
        for (name, said) in [
            ("near", "description-near error-near"),
            ("far[0]", "error-far"),
        ] {
            let (_, tag) = html
                .split_once(&format!(r#"id="{name}_autocomplete""#))
                .unwrap();
            let (tag, _) = tag.split_once('>').unwrap();
            let all: Vec<&str> = tag.split("aria-describedby=\"").skip(1).collect();
            assert_eq!(all.len(), 1, "{name}: {tag}");
            assert_eq!(all[0].split('"').next().unwrap().trim(), said, "{name}");
            assert_eq!(tag.matches("aria-invalid").count(), 1, "{name}: {tag}");
        }
    }

    #[test]
    fn test_is_admin_path() {
        assert!(ThemeEngine::is_admin_path("/admin"));
        assert!(ThemeEngine::is_admin_path("/admin/structure/types"));
        assert!(!ThemeEngine::is_admin_path("/item/123"));
        assert!(!ThemeEngine::is_admin_path("/"));
    }

    #[test]
    fn test_page_suggestions() {
        let suggestions = ThemeEngine::page_suggestions("/admin/structure/types");
        assert_eq!(
            suggestions,
            vec!["page--admin--structure--types", "page--admin", "page"]
        );

        let suggestions = ThemeEngine::page_suggestions("/item/123");
        assert_eq!(suggestions, vec!["page--item--123", "page"]);
    }

    #[test]
    fn test_item_suggestions() {
        use std::collections::HashMap;
        use uuid::Uuid;

        let item = Item {
            id: Uuid::nil(),
            item_type: "blog".to_string(),
            title: "Test".to_string(),
            fields: HashMap::new(),
            status: 1,
            author_id: Uuid::nil(),
            current_revision_id: None,
            stage_id: trovato_sdk::types::live_stage_id(),
            created: 0,
            changed: 0,
            language: None,
            comment_mode: None,
        };

        let suggestions = ThemeEngine::item_suggestions(&item);
        assert_eq!(suggestions.len(), 6);
        assert!(suggestions[0].starts_with("elements/item--blog--"));
        assert!(suggestions[1].starts_with("lens/full--blog--"));
        assert_eq!(suggestions[2], "elements/item--blog");
        assert_eq!(suggestions[3], "lens/full--blog");
        assert_eq!(suggestions[4], "elements/item");
        assert_eq!(suggestions[5], "lens/full");
    }

    #[test]
    fn test_format_date_filter_with_valid_timestamp() {
        let mut tera = Tera::default();
        ThemeEngine::register_filters(&mut tera, None);

        tera.add_raw_template("test", "{{ ts | format_date }}")
            .unwrap();
        let mut ctx = tera::Context::new();
        ctx.insert("ts", &1739577600_i64); // 2025-02-15 00:00:00 UTC
        let result = tera.render("test", &ctx).unwrap();
        assert_eq!(result, "February 15, 2025");
    }

    /// A front-end render, inside a request whose language is Italian, with
    /// no locale service (`trovato_locale` off): the date is Italian, `t`
    /// returns the source, and the render is not an admin one.
    #[test]
    fn a_request_language_renders_dates_and_falls_back_to_the_source_without_a_locale() {
        let mut tera = Tera::default();
        ThemeEngine::register_filters(&mut tera, None);
        tera.add_raw_template(
            "test",
            "{{ ts | format_date }}|{{ ts | format_date(time=true) }}|{{ t(s=\"Log in\") }}|{{ admin_render() }}",
        )
        .unwrap();
        let mut ctx = tera::Context::new();
        ctx.insert("ts", &1739620800_i64); // 2025-02-15 12:00:00 UTC
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let result = rt.block_on(crate::i18n::scope_request(async {
            crate::i18n::set_request_language("it", "/it");
            tera.render("test", &ctx).unwrap()
        }));
        assert_eq!(
            result,
            "15 febbraio 2025|15 febbraio 2025, 12:00|Log in|false"
        );
        // An RFC 3339 string formats the same.
        tera.add_raw_template("rfc", "{{ ts | format_date(locale=\"en\", time=true) }}")
            .unwrap();
        ctx.insert("ts", "2025-02-15T12:00:00Z");
        assert_eq!(
            tera.render("rfc", &ctx).unwrap(),
            "February 15, 2025 at 12:00 PM"
        );
    }

    #[test]
    fn test_format_date_filter_with_zero() {
        let mut tera = Tera::default();
        ThemeEngine::register_filters(&mut tera, None);

        tera.add_raw_template("test", "{{ ts | format_date }}")
            .unwrap();
        let mut ctx = tera::Context::new();
        ctx.insert("ts", &0_i64);
        let result = tera.render("test", &ctx).unwrap();
        assert_eq!(result, "January 1, 1970");
    }

    #[test]
    fn test_format_date_filter_with_string() {
        let mut tera = Tera::default();
        ThemeEngine::register_filters(&mut tera, None);

        tera.add_raw_template("test", "{{ ts | format_date }}")
            .unwrap();
        let mut ctx = tera::Context::new();
        ctx.insert("ts", "not a number");
        let result = tera.render("test", &ctx).unwrap();
        assert_eq!(result, "");
    }

    #[test]
    fn test_format_date_german_locale() {
        let mut tera = Tera::default();
        ThemeEngine::register_filters(&mut tera, None);

        tera.add_raw_template("test", r#"{{ ts | format_date(locale="de") }}"#)
            .unwrap();
        let mut ctx = tera::Context::new();
        ctx.insert("ts", &1739577600_i64); // 2025-02-15 00:00:00 UTC
        let result = tera.render("test", &ctx).unwrap();
        // German CLDR format with localized month name
        assert_eq!(result, "15. Februar 2025", "German format: {result}");
    }

    #[test]
    fn test_format_date_japanese_locale() {
        let mut tera = Tera::default();
        ThemeEngine::register_filters(&mut tera, None);

        tera.add_raw_template("test", r#"{{ ts | format_date(locale="ja") }}"#)
            .unwrap();
        let mut ctx = tera::Context::new();
        ctx.insert("ts", &1739577600_i64);
        let result = tera.render("test", &ctx).unwrap();
        // Japanese CLDR format
        assert_eq!(result, "2025年2月15日", "Japanese format: {result}");
    }

    // SECURITY REGRESSION TEST — B151: the `text_format` filter sanitizes
    // full_html without needing `| safe`, and its output is never re-escaped.
    #[test]
    fn test_text_format_filter_cleans_full_html_without_safe() {
        let mut tera = Tera::default();
        ThemeEngine::register_filters(&mut tera, None);

        tera.add_raw_template("test", r#"{{ value | text_format(format="full_html") }}"#)
            .unwrap();
        let mut ctx = tera::Context::new();
        ctx.insert(
            "value",
            r#"<p class="lead">Hi</p><script>alert(1)</script>"#,
        );
        let result = tera.render("test", &ctx).unwrap();
        assert!(result.contains(r#"<p class="lead">Hi</p>"#), "{result}");
        assert!(
            !result.contains("&lt;p"),
            "escaped despite is_safe: {result}"
        );
        assert!(!result.contains("script"), "{result}");
    }

    #[test]
    fn test_text_format_filter_is_safe() {
        use tera::Filter;
        assert!(TextFormatFilter.is_safe());
    }

    #[test]
    fn test_format_date_localized_month_names() {
        // Verify all locales produce correct month names (not English)
        let ts = 1711756800_i64; // 2024-03-30 00:00:00 UTC
        let dt = chrono::DateTime::from_timestamp(ts, 0).unwrap();

        assert_eq!(format_date_localized(&dt, "de"), "30. März 2024");
        assert_eq!(format_date_localized(&dt, "fr"), "30 mars 2024");
        assert_eq!(format_date_localized(&dt, "es"), "30 de marzo de 2024");
        assert_eq!(format_date_localized(&dt, "it"), "30 marzo 2024");
        assert_eq!(format_date_localized(&dt, "ja"), "2024年3月30日");
        assert_eq!(format_date_localized(&dt, "ko"), "2024년 3월 30일");
        assert_eq!(format_date_localized(&dt, "pl"), "30 marca 2024");
        assert_eq!(format_date_localized(&dt, "en"), "March 30, 2024");
    }

    #[test]
    fn test_format_date_custom_format_overrides_locale() {
        let mut tera = Tera::default();
        ThemeEngine::register_filters(&mut tera, None);

        tera.add_raw_template(
            "test",
            r#"{{ ts | format_date(locale="de", format="%Y-%m-%d") }}"#,
        )
        .unwrap();
        let mut ctx = tera::Context::new();
        ctx.insert("ts", &1739577600_i64);
        let result = tera.render("test", &ctx).unwrap();
        assert_eq!(result, "2025-02-15");
    }

    #[test]
    fn markdown_filter_renders_basic_markdown() {
        let mut tera = Tera::default();
        ThemeEngine::register_filters(&mut tera, None);

        tera.add_raw_template("test", "{{ body | markdown | safe }}")
            .unwrap();
        let mut ctx = tera::Context::new();
        ctx.insert("body", "# Hello\n\nThis is **bold** and *italic*.");
        let result = tera.render("test", &ctx).unwrap();

        assert!(result.contains("<h1>Hello</h1>"));
        assert!(result.contains("<strong>bold</strong>"));
        assert!(result.contains("<em>italic</em>"));
    }

    #[test]
    fn markdown_filter_renders_links_and_lists() {
        let mut tera = Tera::default();
        ThemeEngine::register_filters(&mut tera, None);

        tera.add_raw_template("test", "{{ body | markdown | safe }}")
            .unwrap();
        let mut ctx = tera::Context::new();
        ctx.insert("body", "- Item 1\n- [Link](https://example.com)");
        let result = tera.render("test", &ctx).unwrap();

        assert!(result.contains("<li>"));
        assert!(result.contains("https://example.com"));
    }

    #[test]
    fn markdown_filter_sanitizes_dangerous_html() {
        let mut tera = Tera::default();
        ThemeEngine::register_filters(&mut tera, None);

        tera.add_raw_template("test", "{{ body | markdown | safe }}")
            .unwrap();
        let mut ctx = tera::Context::new();
        ctx.insert("body", "Hello <script>alert('xss')</script> world");
        let result = tera.render("test", &ctx).unwrap();

        assert!(
            !result.contains("<script>"),
            "script tags must be stripped: {result}"
        );
        assert!(result.contains("Hello"));
        assert!(result.contains("world"));
    }

    /// Render `body` through the real `markdown` filter.
    fn markdown(body: &str) -> String {
        let mut tera = Tera::default();
        ThemeEngine::register_filters(&mut tera, None);
        tera.add_raw_template("test", "{{ body | markdown | safe }}")
            .unwrap();
        let mut ctx = tera::Context::new();
        ctx.insert("body", body);
        tera.render("test", &ctx).unwrap()
    }

    /// The `markdown` filter and `render_markdown` are one renderer: render
    /// `body` both ways, require the same bytes, and return them.
    fn both_ways(body: &str) -> String {
        let direct = render_markdown(body, 1);
        assert_eq!(
            markdown(body),
            direct,
            "the filter and render_markdown must agree"
        );
        direct
    }

    /// A pipe table renders as a table, and its column alignment survives
    /// sanitizing as a class rather than as the inline `style` pulldown-cmark
    /// writes, which the sanitizer drops and the CSP forbids.
    #[test]
    fn a_table_renders_with_alignment_classes() {
        let result = both_ways(
            "| Tool | Language | Users | Notes |\n\
             |:-----|:--------:|------:|-------|\n\
             | k6 | JavaScript | 100 | fast |\n\
             | Locust | Python | 50 | flexible |\n",
        );
        assert_eq!(
            result,
            "<table><thead><tr>\
             <th class=\"align-left\">Tool</th>\
             <th class=\"align-center\">Language</th>\
             <th class=\"align-right\">Users</th>\
             <th>Notes</th>\
             </tr></thead><tbody>\n\
             <tr><td class=\"align-left\">k6</td>\
             <td class=\"align-center\">JavaScript</td>\
             <td class=\"align-right\">100</td>\
             <td>fast</td></tr>\n\
             <tr><td class=\"align-left\">Locust</td>\
             <td class=\"align-center\">Python</td>\
             <td class=\"align-right\">50</td>\
             <td>flexible</td></tr>\n\
             </tbody></table>\n"
        );
        assert!(!result.contains("style"), "no inline style: {result}");
    }

    /// A footnote renders as a numbered reference linking to its definition,
    /// with ids that cannot collide with a heading's or a template's.
    #[test]
    fn a_footnote_renders_as_a_linked_reference_and_definition() {
        let result = both_ways("Load tests need a baseline.[^base]\n\n[^base]: Measured first.\n");
        assert_eq!(
            result,
            "<p>Load tests need a baseline.<sup class=\"footnote-reference\">\
             <a href=\"#fn-1\" id=\"fnref-1\" rel=\"noopener noreferrer\">1</a></sup></p>\n\
             <div class=\"footnote-definition\" id=\"fn-1\">\
             <sup class=\"footnote-definition-label\">1</sup>\n\
             <p>Measured first.</p>\n\
             </div>\n"
        );
    }

    /// A second reference to the same footnote links to it too, without a
    /// second element carrying the first one's id.
    #[test]
    fn a_repeated_footnote_reference_does_not_repeat_its_id() {
        let result = both_ways("One[^a] and again[^a].\n\n[^a]: Note.\n");
        assert_eq!(result.matches("id=\"fnref-1\"").count(), 1, "{result}");
        assert_eq!(result.matches("href=\"#fn-1\"").count(), 2, "{result}");
    }

    #[test]
    fn strikethrough_renders_as_del() {
        assert_eq!(
            both_ways("~~k6 0.18~~ k6 0.19\n"),
            "<p><del>k6 0.18</del> k6 0.19</p>\n"
        );
    }

    /// A task list item renders a checkbox nobody can tick. The exact bytes
    /// matter: with two forced attributes their order came out of a HashMap
    /// and changed between test processes.
    #[test]
    fn a_task_list_renders_disabled_checkboxes() {
        assert_eq!(
            both_ways("- [x] Write the test\n- [ ] Ship it\n"),
            "<ul>\n\
             <li><input type=\"checkbox\" checked=\"\" disabled=\"\">\nWrite the test</li>\n\
             <li><input type=\"checkbox\" disabled=\"\">\nShip it</li>\n\
             </ul>\n"
        );
    }

    /// What the new allowances let through is exactly what the renderer
    /// writes: raw HTML in the source cannot use them to smuggle anything else.
    #[test]
    fn the_extension_allowances_admit_nothing_else() {
        let result = both_ways(
            "<input type=\"text\" name=\"q\" value=\"x\" form=\"login\" onfocus=\"steal()\">\n\n\
             <table><tr><td class=\"align-left evil\" style=\"color:red\" id=\"fn-1\">x</td></tr></table>\n\n\
             <div id=\"main\" class=\"footnote-definition\">y</div>\n\n\
             <a href=\"#top\" id=\"fnref-1x\">z</a>\n",
        );
        assert!(
            result.contains("<input disabled=\"\">"),
            "an input is disabled, and keeps no type but checkbox: {result}"
        );
        for forbidden in [
            "text",
            "name=",
            "value=",
            "form=",
            "onfocus",
            "steal",
            "evil",
            "style",
            "color",
            "id=\"fn-1\"",
            "main",
            "fnref-1x",
        ] {
            assert!(
                !result.contains(forbidden),
                "{forbidden} survived: {result}"
            );
        }
        assert!(result.contains("class=\"align-left\""), "{result}");
        assert!(result.contains("class=\"footnote-definition\""), "{result}");
    }

    /// What `commonmark_output_is_unchanged_by_the_extensions`'s source rendered
    /// as before the extensions were turned on, captured from `origin/main`.
    const COMMONMARK_BASELINE: &str = "<h1>Title</h1>\n<p>Some <em>emphasis</em>, <strong>strong</strong>, <code>code</code> and a <a href=\"https://www.tag1.com/\" title=\"Tag1\" rel=\"noopener noreferrer\">link</a>.</p>\n<h2>Section</h2>\n<pre><code class=\"language-rust\">fn main() {}\n</code></pre>\n<blockquote>\n<p>A quote -- with \"quotes\" and ... dots.</p>\n</blockquote>\n<ol>\n<li>one</li>\n<li>two</li>\n</ol>\n<ul>\n<li>a</li>\n<li>b</li>\n</ul>\n<hr>\n<p>A | B</p>\n<p>~single tilde~ and [ ] brackets [^x]</p>\n";

    /// The same source with `min_heading = 2`, captured the same way.
    const COMMONMARK_BASELINE_MIN_HEADING_2: &str = "<h2>Title</h2>\n<p>Some <em>emphasis</em>, <strong>strong</strong>, <code>code</code> and a <a href=\"https://www.tag1.com/\" title=\"Tag1\" rel=\"noopener noreferrer\">link</a>.</p>\n<h2>Section</h2>\n<pre><code class=\"language-rust\">fn main() {}\n</code></pre>\n<blockquote>\n<p>A quote -- with \"quotes\" and ... dots.</p>\n</blockquote>\n<ol>\n<li>one</li>\n<li>two</li>\n</ol>\n<ul>\n<li>a</li>\n<li>b</li>\n</ul>\n<hr>\n<p>A | B</p>\n<p>~single tilde~ and [ ] brackets [^x]</p>\n";

    /// Turning the extensions on changes nothing that was not using them:
    /// these are the bytes CommonMark only rendering produced.
    #[test]
    fn commonmark_output_is_unchanged_by_the_extensions() {
        let source = "# Title\n\nSome *emphasis*, **strong**, `code` and a \
                      [link](https://www.tag1.com/ \"Tag1\").\n\n\
                      ## Section\n\n```rust\nfn main() {}\n```\n\n\
                      > A quote -- with \"quotes\" and ... dots.\n\n\
                      1. one\n2. two\n\n* a\n* b\n\n---\n\n\
                      A | B\n\n~single tilde~ and [ ] brackets [^x]\n";
        // The fenced block is highlighted since BG46a, which is not an
        // extension: the rest of the bytes are the baseline's.
        let highlighted = |baseline: &str| {
            baseline.replace(
                "<pre><code class=\"language-rust\">fn main() {}\n</code></pre>",
                &crate::content::block_render::code_block("fn main() {}\n", "rust"),
            )
        };
        assert_eq!(both_ways(source), highlighted(COMMONMARK_BASELINE));
        assert_eq!(
            render_markdown(source, 2),
            highlighted(COMMONMARK_BASELINE_MIN_HEADING_2)
        );
    }

    /// The defect, stated directly: `ammonia::clean`'s defaults stripped every
    /// class, so the language of a fenced block was erased and no highlighter
    /// could tell what it was.
    #[test]
    fn a_fenced_block_keeps_its_language_class() {
        let result = markdown("```rust\nfn main() {}\n```");
        assert!(
            result.contains("class=\"language-rust\""),
            "the language class is what makes highlighting possible: {result}"
        );
        assert!(result.contains("<code"), "got {result}");
    }

    /// The other half of the bargain: allowing `class` back must not allow it
    /// everywhere.
    #[test]
    fn an_arbitrary_class_on_a_div_is_still_stripped() {
        let result = markdown("<div class=\"totally-fine\">text</div>");
        assert!(
            !result.contains("totally-fine"),
            "class is allowed on code, pre and span only: {result}"
        );
        assert!(result.contains("text"), "the content survives: {result}");
    }

    /// A class on an allowed element is still filtered by value: `class` on
    /// `code` is not a free-form attribute.
    #[test]
    fn an_arbitrary_class_on_code_is_stripped() {
        let result = markdown("<code class=\"evil sneaky\">x</code>");
        assert!(!result.contains("evil"), "got {result}");
        assert!(!result.contains("sneaky"), "got {result}");
        assert!(
            !result.contains("class=\"\""),
            "an emptied allowlist drops the attribute rather than leaving it empty: {result}"
        );
    }

    /// A block carrying both a language and a stray class keeps only the
    /// language.
    #[test]
    fn a_mixed_class_list_keeps_only_what_is_allowed() {
        let result = markdown("<code class=\"language-rust pwned\">x</code>");
        assert!(result.contains("language-rust"), "got {result}");
        assert!(!result.contains("pwned"), "got {result}");
    }

    /// The allowlist is per element: a language class belongs on the block, a
    /// token class on a span, and neither is accepted in the other's place.
    #[test]
    fn the_class_allowlist_is_per_element() {
        assert!(is_allowed_class("code", "language-rust"));
        assert!(is_allowed_class("span", "tok-keyword"));

        assert!(
            !is_allowed_class("span", "language-rust"),
            "a language belongs on the block, not on a token span"
        );
        assert!(
            !is_allowed_class("code", "tok-keyword"),
            "a token class belongs on a span"
        );
        assert!(!is_allowed_class("pre", "language-rust"));
        assert!(!is_allowed_class("div", "language-rust"));
        assert!(!is_allowed_class("p", "tok-keyword"));
    }

    /// `language-` is a prefix, not an escape hatch: the name after it is bounded
    /// to the characters real language names use.
    #[test]
    fn a_language_name_cannot_smuggle_anything() {
        assert!(is_allowed_class("code", "language-c++"));
        assert!(is_allowed_class("code", "language-c#"));
        assert!(is_allowed_class("code", "language-objective-c"));

        assert!(
            !is_allowed_class("code", "language-"),
            "empty is not a name"
        );
        assert!(!is_allowed_class("code", "language-a b"));
        assert!(!is_allowed_class("code", "language-<script>"));
        assert!(!is_allowed_class("code", "language-a/../b"));
        assert!(
            !is_allowed_class("code", &format!("language-{}", "x".repeat(33))),
            "a name long enough to be a payload is not a name"
        );
        assert!(!is_allowed_class("span", "tok-"), "empty suffix");
        assert!(!is_allowed_class("span", "tok-a b"));
    }

    /// A Rust block from the block editor and a fenced Rust block in
    /// Markdown are highlighted the same way: classed token spans, never an
    /// inline style.
    #[test]
    fn both_code_paths_highlight_with_classed_tokens_and_no_style() {
        let rust = "fn main() {\n    let s = \"<hi>\";\n}\n";
        let block = serde_json::json!({"type": "code", "data": {"code": rust, "language": "rust"}});
        for (path, html) in [
            ("block", crate::content::render_blocks(&[block])),
            ("markdown", both_ways(&format!("```rust\n{rust}```\n"))),
        ] {
            assert!(
                html.contains(r#"<pre><code class="language-rust">"#),
                "{path}: {html}"
            );
            for token in ["tok-storage", "tok-string", "tok-punctuation"] {
                assert!(html.contains(token), "{path} has no {token}: {html}");
            }
            assert!(html.contains("&lt;hi&gt;"), "{path}: {html}");
            assert!(!html.contains("style="), "{path}: {html}");
        }
    }

    /// One render highlights at most [`HIGHLIGHT_BUDGET`] bytes of fenced
    /// code: a fence that does not fit in what is left is escaped plain text
    /// in the same named block, and a later fence that fits is highlighted.
    #[test]
    fn markdown_highlighting_stops_at_its_budget() {
        let line = "let x = 1;\n";
        let big = line.repeat(HIGHLIGHT_BUDGET / line.len() - 10);
        let rest = line.repeat(20);
        let markdown = format!("```rust\n{big}```\n\n```rust\n{rest}```\n\n```rust\n{line}```\n");
        let html = render_markdown(&markdown, 1);
        let blocks: Vec<&str> = html.split("<pre>").skip(1).collect();
        assert_eq!(blocks.len(), 3, "{}", &html[..200]);
        assert!(blocks[0].contains("tok-storage"), "the first fence fits");
        assert!(
            blocks[1].starts_with(r#"<code class="language-rust">let x = 1;"#)
                && !blocks[1].contains("<span"),
            "the second fence is past the budget: {}",
            &blocks[1][..80]
        );
        assert!(blocks[2].contains("tok-storage"), "the third fence fits");
    }

    /// A rustdoc fence (`rust,ignore`) is highlighted as Rust.
    #[test]
    fn a_rustdoc_fence_is_highlighted_as_rust() {
        let html = both_ways("```rust,no_run\nfn main() {}\n```\n");
        assert!(
            html.contains(r#"<pre><code class="language-rust">"#),
            "{html}"
        );
        assert!(html.contains("tok-storage"), "{html}");
    }

    /// A language syntect does not know stays escaped plain text on both
    /// paths, and names no class.
    #[test]
    fn an_unknown_language_renders_plain_escaped_text() {
        let block = serde_json::json!({"type": "code", "data": {"code": "a < b\n", "language": "nosuchlang"}});
        for (path, html) in [
            ("block", crate::content::render_blocks(&[block])),
            ("markdown", both_ways("```nosuchlang\na < b\n```\n")),
        ] {
            assert!(html.contains("<pre><code>a &lt; b"), "{path}: {html}");
            assert!(!html.contains("<span"), "{path}: {html}");
        }
    }

    /// The Markdown sanitizer keeps `tok-[a-z-]+` on a span and
    /// `language-[a-z0-9+#-]+` on code when syntect knows the language, and
    /// no other class, wherever the source wrote it.
    #[test]
    fn markdown_keeps_only_token_and_language_classes() {
        for (source, kept) in [
            (r#"<span class="evil">x</span>"#, "<span>x</span>"),
            (
                r#"<span class="tok-keyword" onclick="steal()">x</span>"#,
                r#"<span class="tok-keyword">x</span>"#,
            ),
            (
                r#"<span class="tok-x evil">x</span>"#,
                r#"<span class="tok-x">x</span>"#,
            ),
            (
                r#"<span class="hljs-keyword token">x</span>"#,
                "<span>x</span>",
            ),
            (
                r#"<pre><code class="language-rust"><span class="token keyword">fn</span></code></pre>"#,
                r#"<pre><code class="language-rust"><span>fn</span></code></pre>"#,
            ),
            (r#"<span class="tok-a1 tok-">x</span>"#, "<span>x</span>"),
            (r#"<span class="language-rust">x</span>"#, "<span>x</span>"),
            (
                r#"<code class="language-c++ evil">x</code>"#,
                r#"<code class="language-c++">x</code>"#,
            ),
            (r#"<code class="language-Rust">x</code>"#, "<code>x</code>"),
            (
                r#"<code class="language-nosuchlang">x</code>"#,
                "<code>x</code>",
            ),
            (r#"<code class="lang-rust">x</code>"#, "<code>x</code>"),
            (r#"<code class="tok-keyword">x</code>"#, "<code>x</code>"),
            (
                r#"<pre class="language-rust"><code>x</code></pre>"#,
                "<pre><code>x</code></pre>",
            ),
        ] {
            let html = both_ways(source);
            assert!(html.contains(kept), "{source} became {html}");
        }
    }

    /// Everything else ammonia's defaults remove stays removed.
    #[test]
    fn allowing_class_did_not_allow_anything_else() {
        let result = markdown(
            "<code class=\"language-rust\" style=\"color:red\" onclick=\"steal()\">x</code>",
        );
        assert!(result.contains("language-rust"), "got {result}");
        assert!(!result.contains("style"), "got {result}");
        assert!(!result.contains("onclick"), "got {result}");
        assert!(!result.contains("steal"), "got {result}");
    }

    #[test]
    fn markdown_filter_handles_empty_input() {
        let mut tera = Tera::default();
        ThemeEngine::register_filters(&mut tera, None);

        tera.add_raw_template("test", "{{ body | markdown | safe }}")
            .unwrap();
        let mut ctx = tera::Context::new();
        ctx.insert("body", "");
        let result = tera.render("test", &ctx).unwrap();

        assert!(result.trim().is_empty());
    }

    #[test]
    fn markdown_filter_handles_non_string_input() {
        let mut tera = Tera::default();
        ThemeEngine::register_filters(&mut tera, None);

        tera.add_raw_template("test", "{{ body | markdown | safe }}")
            .unwrap();
        let mut ctx = tera::Context::new();
        ctx.insert("body", &42);
        let result = tera.render("test", &ctx).unwrap();

        assert!(result.is_empty());
    }

    #[test]
    fn responsive_image_filter_generates_picture() {
        crate::services::image_style::set_serving(true);
        let mut tera = Tera::default();
        ThemeEngine::register_filters(&mut tera, None);

        tera.add_raw_template(
            "test",
            r#"{{ url | responsive_image(alt="Photo", widths="400,800") | safe }}"#,
        )
        .unwrap();
        let mut ctx = tera::Context::new();
        ctx.insert("url", "/files/2026/12/photo.jpg");
        let result = tera.render("test", &ctx).unwrap();

        assert!(result.contains("<picture>"), "missing <picture>: {result}");
        assert!(
            result.contains("image/avif"),
            "missing avif source: {result}"
        );
        // B478h, defect 1: every source is a derivative in its own format,
        // never the original's path with an extension appended.
        assert!(
            !result.contains(".jpg.avif") && !result.contains(".jpg.webp"),
            "{result}"
        );
        assert!(
            result.contains("/files/styles/w400_avif."),
            "missing w400: {result}"
        );
        assert!(
            result.contains("/files/styles/w800_jpeg."),
            "missing w800: {result}"
        );
        assert!(result.contains("/2026/12/photo.jpg 800w"), "{result}");
        assert!(result.contains("alt=\"Photo\""), "missing alt: {result}");
        assert!(
            result.contains("loading=\"lazy\""),
            "missing lazy: {result}"
        );
    }

    /// **B85b.** An alt is text in an attribute: a quote in it cannot end the
    /// attribute, and markup in it is not kept. It used to go through
    /// `ammonia::clean`, which writes `"` as it is.
    #[test]
    fn responsive_image_alt_cannot_leave_its_attribute() {
        crate::services::image_style::set_serving(true);
        let mut tera = Tera::default();
        ThemeEngine::register_filters(&mut tera, None);
        tera.add_raw_template(
            "test",
            r#"{{ url | responsive_image(alt=alt, loading=loading) | safe }}"#,
        )
        .unwrap();
        let mut ctx = tera::Context::new();
        ctx.insert("url", "/files/2026/12/a\"b.jpg");
        ctx.insert("alt", "Tom & <b>Jerry</b>\" onerror=\"alert(1)");
        ctx.insert("loading", "lazy\" onload=\"x");
        let result = tera.render("test", &ctx).unwrap();
        assert!(
            result.contains("alt=\"Tom &amp; Jerry&quot; onerror=&quot;alert(1)\""),
            "{result}"
        );
        assert!(!result.contains("\" onerror"), "{result}");
        assert!(!result.contains("\" onload"), "{result}");
        // The quote in the path is percent encoded in every address (B478h),
        // so it never reaches the attribute at all.
        assert!(result.contains("a%22b.jpg"), "{result}");
        assert!(
            !result.contains("a\"b") && !result.contains("a&quot;b"),
            "{result}"
        );
    }

    #[test]
    fn responsive_image_filter_empty_url() {
        let mut tera = Tera::default();
        ThemeEngine::register_filters(&mut tera, None);

        tera.add_raw_template("test", r#"{{ url | responsive_image(alt="X") }}"#)
            .unwrap();
        let mut ctx = tera::Context::new();
        ctx.insert("url", "");
        let result = tera.render("test", &ctx).unwrap();
        assert!(result.is_empty());
    }

    // --- Template search path (multi-root overlay) ---

    /// Build a throwaway template root and return its path.
    fn scratch_root(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "trovato_tpl_{}_{}_{}",
            tag,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create scratch template root");
        dir
    }

    fn write_template(root: &Path, rel: &str, body: &str) {
        let path = root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("create template subdir");
        }
        std::fs::write(path, body).expect("write template");
    }

    /// A plugin's page template is refused at load (B364): the admin people
    /// page resolves to the kernel's page template, and the plugin's other
    /// templates load. The same file in a non plugin root (an app overlay, as
    /// a theme is) still loads.
    #[test]
    fn a_plugin_page_template_is_refused_and_its_other_templates_load() {
        let kernel = scratch_root("b364_kernel");
        let plugin = scratch_root("b364_plugin");
        write_template(&kernel, "page--admin.html", "KERNEL ADMIN PAGE");
        write_template(&kernel, "page.html", "KERNEL PAGE");
        write_template(&plugin, "page--admin--people.html", "PLUGIN PAGE");
        write_template(&plugin, "html.html", "PLUGIN HTML");
        write_template(&plugin, "maintenance--x.html", "PLUGIN MAINTENANCE");
        write_template(&plugin, "elements/b364-card.html", "PLUGIN CARD");

        let engine = ThemeEngine::with_plugin_templates(
            &[("b364_fixture".to_string(), plugin.clone())],
            &[plugin.clone(), kernel.clone()],
            None,
            Default::default(),
        )
        .expect("the engine builds");
        let names: Vec<&str> = engine.tera.get_template_names().collect();
        for refused in [
            "page--admin--people.html",
            "html.html",
            "maintenance--x.html",
        ] {
            assert!(!names.contains(&refused), "{refused} loaded: {names:?}");
        }
        assert!(names.contains(&"elements/b364-card.html"));
        assert_eq!(
            engine
                .resolve_template(&["page--admin--people", "page--admin", "page"])
                .as_deref(),
            Some("page--admin.html")
        );

        // Not a plugin's root: an app overlay keeps its page templates.
        let app = ThemeEngine::new(&[kernel.clone(), plugin.clone()], None, Default::default())
            .expect("the engine builds");
        assert!(
            app.tera
                .get_template_names()
                .any(|n| n == "page--admin--people.html")
        );

        std::fs::remove_dir_all(&kernel).ok();
        std::fs::remove_dir_all(&plugin).ok();
    }

    #[test]
    fn only_page_html_and_maintenance_families_are_refused_to_plugins() {
        for name in [
            "page.html",
            "page--front.html",
            "page--admin--people.html",
            "html.html",
            "html--x.html",
            "maintenance.html",
            "maintenance-page--x.html",
            "pager.html",
        ] {
            assert!(!plugin_may_ship(name), "{name}");
        }
        for name in [
            "elements/page.html",
            "pb/page-card.html",
            "gather/pager.html",
            "item.html",
        ] {
            assert!(plugin_may_ship(name), "{name}");
        }
    }

    /// No in tree plugin ships a template the loader refuses, so the rule
    /// takes nothing from one. The test fixtures are exempt: `test_plugin_api`
    /// ships `page--admin--people.html` on purpose, to prove it is refused.
    #[test]
    fn no_in_tree_plugin_ships_a_page_template() {
        let plugins = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../plugins");
        for entry in std::fs::read_dir(&plugins).unwrap().flatten() {
            if entry.file_name().to_string_lossy().starts_with("test_") {
                continue;
            }
            let templates = entry.path().join("templates");
            for (_, name) in ThemeEngine::collect_templates(&templates) {
                assert!(
                    plugin_may_ship(&name),
                    "{} ships {name}",
                    entry.path().display()
                );
            }
        }
    }

    /// A template in a later root must be able to `extend` one from an earlier
    /// root.
    ///
    /// Regression test. The first cut of the search path built one Tera per
    /// directory and then `extend`ed them together, which cannot resolve
    /// inheritance across roots: constructing the overlay's Tera failed with
    /// "is inheriting from 'gather/query.html', which doesn't exist or isn't
    /// loaded", the engine fell back to `empty()`, and every page silently
    /// rendered untemplated. Cross-root inheritance is the whole point of an
    /// app overlay, so it is the thing worth pinning down.
    #[test]
    fn overlay_template_can_extend_a_base_from_an_earlier_root() {
        let kernel = scratch_root("kernel");
        let app = scratch_root("app");

        write_template(
            &kernel,
            "gather/query.html",
            "BASE[{% block body %}{% endblock %}]",
        );
        write_template(
            &app,
            "gather/query--app.html",
            "{% extends \"gather/query.html\" %}{% block body %}APP{% endblock %}",
        );

        let engine = ThemeEngine::new(&[kernel.clone(), app.clone()], None, Default::default())
            .expect("engine must build with a cross-root inheritance chain");

        let rendered = engine
            .tera
            .render("gather/query--app.html", &tera::Context::new())
            .expect("overlay template renders");
        assert_eq!(rendered, "BASE[APP]");

        std::fs::remove_dir_all(&kernel).ok();
        std::fs::remove_dir_all(&app).ok();
    }

    /// A later root wins on a name collision, so an app can override a kernel
    /// template without editing the kernel tree.
    #[test]
    fn later_root_overrides_same_named_template() {
        let kernel = scratch_root("kernel_override");
        let app = scratch_root("app_override");

        write_template(&kernel, "elements/item.html", "KERNEL");
        write_template(&app, "elements/item.html", "APP");

        let engine = ThemeEngine::new(&[kernel.clone(), app.clone()], None, Default::default())
            .expect("engine builds");
        let rendered = engine
            .tera
            .render("elements/item.html", &tera::Context::new())
            .expect("renders");
        assert_eq!(rendered, "APP", "the later root must win");

        std::fs::remove_dir_all(&kernel).ok();
        std::fs::remove_dir_all(&app).ok();
    }

    /// A display override the lint refuses, or that does not parse, gives
    /// way to the stock template it overrides, and the engine still builds.
    #[test]
    fn a_broken_display_override_falls_back_to_the_stock_template() {
        let kernel = scratch_root("kernel_lens_fallback");
        let app = scratch_root("app_lens_fallback");

        write_template(&kernel, "lens/full.html", "STOCK");
        write_template(&app, "lens/full.html", "{{ item.title | safe }}");
        write_template(&app, "lens/full--x.html", "{% if %}broken");

        let engine = ThemeEngine::new(&[kernel.clone(), app.clone()], None, Default::default())
            .expect("a broken display override never stops a start");
        let rendered = engine
            .tera
            .render("lens/full.html", &tera::Context::new())
            .expect("the stock template is still there");
        assert_eq!(rendered, "STOCK");
        assert!(
            engine.tera.get_template("lens/full--x.html").is_err(),
            "the override that does not parse is not loaded"
        );

        std::fs::remove_dir_all(&kernel).ok();
        std::fs::remove_dir_all(&app).ok();
    }

    /// A single-element search path must load templates under exactly the
    /// names the old glob-based loader produced.
    #[test]
    fn single_root_keeps_slash_separated_names() {
        let root = scratch_root("single");
        write_template(&root, "gather/includes/card.html", "CARD");

        let engine = ThemeEngine::new(std::slice::from_ref(&root), None, Default::default())
            .expect("engine builds");
        let rendered = engine
            .tera
            .render("gather/includes/card.html", &tera::Context::new())
            .expect("nested template is named with forward slashes");
        assert_eq!(rendered, "CARD");

        std::fs::remove_dir_all(&root).ok();
    }

    /// A missing overlay directory is not a startup failure.
    #[test]
    fn missing_overlay_directory_is_tolerated() {
        let kernel = scratch_root("kernel_missing");
        write_template(&kernel, "page.html", "OK");

        let scratch = tempfile::tempdir().expect("a scratch directory");
        let absent = scratch.path().join("definitely_absent");

        let engine = ThemeEngine::new(&[kernel.clone(), absent], None, Default::default())
            .expect("absent overlay is tolerated");
        assert_eq!(
            engine
                .tera
                .render("page.html", &tera::Context::new())
                .expect("renders"),
            "OK"
        );

        std::fs::remove_dir_all(&kernel).ok();
    }

    #[test]
    fn empty_search_path_is_rejected() {
        assert!(ThemeEngine::new(&[], None, Default::default()).is_err());
    }

    // --- B138: a template that does not parse is named, not swallowed ---

    /// A search path with one good template and one with a syntax error
    /// fails to build, and the error's own message (what a one-line log
    /// shows) names the broken file's path and carries Tera's parse message,
    /// with the line.
    #[test]
    fn a_template_that_does_not_parse_is_named_with_its_path_and_line() {
        let root = scratch_root("b138_broken");
        write_template(&root, "page.html", "GOOD {{ title }}");
        write_template(
            &root,
            "elements/broken.html",
            "line one\n{% if x %}\nno endif",
        );

        let err = ThemeEngine::new(std::slice::from_ref(&root), None, Default::default())
            .expect_err("a template that does not parse fails the build");
        let message = err.to_string();
        let path = root.join("elements/broken.html");
        assert!(
            message.contains(&path.display().to_string()),
            "the error names the file: {message}"
        );
        assert!(
            message.contains("3:"),
            "the error carries Tera's parse message with the line: {message}"
        );
        assert!(
            !message.contains("page.html"),
            "the good template is not blamed: {message}"
        );

        std::fs::remove_dir_all(&root).ok();
    }

    /// Every broken template is named at once, so an operator fixes them in
    /// one pass rather than one restart per file.
    #[test]
    fn every_template_that_does_not_parse_is_named() {
        let kernel = scratch_root("b138_kernel");
        let app = scratch_root("b138_app");
        write_template(&kernel, "a.html", "{{ unclosed ");
        write_template(&kernel, "b.html", "fine");
        write_template(&app, "c.html", "{% block x %}no end");

        let err = ThemeEngine::new(&[kernel.clone(), app.clone()], None, Default::default())
            .expect_err("broken templates fail the build");
        let message = err.to_string();
        for broken in [kernel.join("a.html"), app.join("c.html")] {
            assert!(
                message.contains(&broken.display().to_string()),
                "{} is named: {message}",
                broken.display()
            );
        }

        std::fs::remove_dir_all(&kernel).ok();
        std::fs::remove_dir_all(&app).ok();
    }

    /// A broken template that a later root replaces is never loaded, so it
    /// does not fail the build: override rules are unchanged.
    #[test]
    fn a_broken_template_overridden_by_a_later_root_is_not_loaded() {
        let kernel = scratch_root("b138_shadowed_kernel");
        let app = scratch_root("b138_shadowed_app");
        write_template(&kernel, "page.html", "{% if broken %}");
        write_template(&app, "page.html", "APP");

        let engine = ThemeEngine::new(&[kernel.clone(), app.clone()], None, Default::default())
            .expect("the overridden template is not parsed");
        assert_eq!(
            engine
                .tera
                .render("page.html", &tera::Context::new())
                .unwrap(),
            "APP"
        );

        std::fs::remove_dir_all(&kernel).ok();
        std::fs::remove_dir_all(&app).ok();
    }

    /// A theme's file keeps its own version whether the engine is given its
    /// themes or the install's versions first.
    #[test]
    fn a_themes_files_keep_their_versions_in_either_order() {
        let stock = tempfile::tempdir().unwrap();
        let themes_root = tempfile::tempdir().unwrap();
        write_template(stock.path(), "base.html", "STOCK");
        let dir = themes_root.path().join("dressed");
        write_template(&dir, "templates/base.html", "DRESSED");
        write_template(&dir, "static/css/dressed.css", "a{}");
        let info = || super::super::registry::ThemeInfo {
            machine_name: "dressed".into(),
            name: "Dressed".into(),
            dir: Some(dir.clone()),
            ..Default::default()
        };
        let stock = [stock.path().to_path_buf()];
        let engine = || ThemeEngine::new(&stock, None, Default::default()).unwrap();
        let versions = || AssetVersions::of_install(&stock, &[]);

        let sheet = "/static/themes/dressed/css/dressed.css";
        let first =
            engine()
                .with_asset_versions(versions())
                .with_themes(vec![info()], &stock, None);
        let last = engine()
            .with_themes(vec![info()], &stock, None)
            .with_asset_versions(versions());
        for engine in [&first, &last] {
            assert!(engine.is_asset_version(versions().install()));
            assert!(!engine.asset_address(sheet).ends_with(versions().install()));
        }
        assert_eq!(first.asset_address(sheet), last.asset_address(sheet));
        assert_eq!(first.all_assets_version(), last.all_assets_version());
    }

    /// A deployment theme whose template does not parse is refused: it is
    /// not offered as a theme, the reason names its file relative to the
    /// theme directory with Tera's message, choosing it leaves the stock
    /// theme active, and the stock theme still renders.
    #[test]
    fn a_theme_that_does_not_parse_is_refused_and_the_stock_theme_renders() {
        let stock = scratch_root("b138_stock");
        let themes_root = scratch_root("b138_themes");
        write_template(&stock, "base.html", "STOCK");
        let dir = themes_root.join("cracked");
        write_template(&dir, "templates/base.html", "{% if title %}CRACKED");

        let info = super::super::registry::ThemeInfo {
            machine_name: "cracked".into(),
            name: "Cracked".into(),
            description: String::new(),
            screenshot: None,
            dir: Some(dir.clone()),
            ..Default::default()
        };
        let engine = ThemeEngine::new(std::slice::from_ref(&stock), None, Default::default())
            .expect("the stock theme builds")
            .with_themes(vec![info], std::slice::from_ref(&stock), None);

        assert!(engine.theme("cracked").is_none(), "not offered as a theme");
        let reason = engine.refusal("cracked").expect("refused, with a reason");
        assert!(
            reason.starts_with("template templates/base.html does not parse"),
            "names the file relative to the theme: {reason}"
        );
        assert!(reason.contains("1:"), "with Tera's line: {reason}");
        assert!(
            !reason.contains(&themes_root.display().to_string()),
            "no server path: {reason}"
        );

        engine.set_active(ActiveThemes {
            default: "cracked".into(),
            admin: "stock".into(),
        });
        assert_eq!(engine.active().default, "stock");
        assert_eq!(
            engine
                .tera()
                .render("base.html", &tera::Context::new())
                .unwrap(),
            "STOCK"
        );

        std::fs::remove_dir_all(&stock).ok();
        std::fs::remove_dir_all(&themes_root).ok();
    }

    /// B123: a stored HTML body through `plain_text` is its text, escaped
    /// once by autoescape: no tag, no script content, no `&amp;amp;`.
    #[test]
    fn plain_text_filter_gives_text_escaped_once() {
        let mut tera = Tera::default();
        ThemeEngine::register_filters(&mut tera, None);
        tera.add_raw_template("t.html", "{{ v | plain_text | truncate(length=200) }}")
            .unwrap();
        let mut ctx = tera::Context::new();
        ctx.insert(
            "v",
            "<p>Tom &amp; Jerry <script>alert(1)</script>said \"hi\"</p>\n<p>&lt;mark&gt;</p>",
        );
        assert_eq!(
            tera.render("t.html", &ctx).unwrap(),
            "Tom &amp; Jerry said &quot;hi&quot; &lt;mark&gt;"
        );
    }

    /// Every line under `dir` that names `striptags`, as `path:line`.
    ///
    /// Any directory or file that cannot be read fails the caller rather than
    /// being skipped, and a file is searched as bytes (lossily decoded), so a
    /// template the walk cannot read or decode is never passed unchecked.
    fn striptags_uses(dir: &std::path::Path) -> Vec<String> {
        let mut found = Vec::new();
        let entries =
            std::fs::read_dir(dir).unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
        for entry in entries {
            let path = entry
                .unwrap_or_else(|e| panic!("cannot read an entry of {}: {e}", dir.display()))
                .path();
            if path.is_dir() {
                found.extend(striptags_uses(&path));
            } else {
                let bytes = std::fs::read(&path)
                    .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
                for (n, line) in String::from_utf8_lossy(&bytes).lines().enumerate() {
                    if line.contains("striptags") {
                        found.push(format!("{}:{}", path.display(), n + 1));
                    }
                }
            }
        }
        found
    }

    /// B398: no stock template uses Tera's `striptags`. It drops tags but
    /// keeps character references, and autoescape then escapes their `&`, so
    /// a stored `Tom &amp; Jerry` printed as `Tom &amp;amp; Jerry`: the
    /// comment admin list and delete page did exactly that. `plain_text`
    /// decodes the references first and is escaped once. The kernel's
    /// `templates/` and every plugin's `templates/` are walked.
    #[test]
    fn no_stock_template_uses_striptags() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let templates = root.join("templates");
        assert!(
            templates.join("admin").is_dir(),
            "the stock templates are not where this test looks"
        );
        let mut dirs = vec![templates];
        let plugins = std::fs::read_dir(root.join("plugins")).expect("read plugins/");
        for plugin in plugins {
            let dir = plugin
                .expect("read a plugins/ entry")
                .path()
                .join("templates");
            if dir.is_dir() {
                dirs.push(dir);
            }
        }

        let found: Vec<String> = dirs.iter().flat_map(|d| striptags_uses(d)).collect();
        assert!(
            found.is_empty(),
            "`striptags` keeps character references, which autoescape then escapes \
             again (`&amp;` prints as `&amp;amp;`); use `plain_text` for teasers and \
             previews instead, e.g. `{{{{ body.value | plain_text | truncate(length=200) }}}}`:\n{}",
            found.join("\n")
        );
    }

    /// The walk behind the guard finds `striptags` in a nested file that is
    /// not valid UTF-8, and fails on a directory it cannot read rather than
    /// passing it unchecked.
    #[test]
    fn the_striptags_walk_checks_what_it_cannot_decode_or_read() {
        let dir =
            std::env::temp_dir().join(format!("b398_striptags_{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(dir.join("nested")).unwrap();
        std::fs::write(
            dir.join("nested/bad.html"),
            b"\xff\xfe {{ x | striptags }}\n",
        )
        .unwrap();
        std::fs::write(dir.join("ok.html"), "{{ x | plain_text }}\n").unwrap();
        let found = striptags_uses(&dir);
        let missing = std::panic::catch_unwind(|| striptags_uses(&dir.join("absent")));
        std::fs::remove_dir_all(&dir).ok();

        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].ends_with("bad.html:1"), "{found:?}");
        assert!(missing.is_err(), "an unreadable directory passed unchecked");
    }

    /// Render `{{ v | render_blocks | safe }}` with `v` bound to `value`.
    fn render_blocks_filter(value: serde_json::Value) -> String {
        let mut tera = Tera::default();
        ThemeEngine::register_filters(&mut tera, None);
        tera.add_raw_template("t", "{{ v | render_blocks | safe }}")
            .unwrap();
        let mut ctx = tera::Context::new();
        ctx.insert("v", &value);
        tera.render("t", &ctx).unwrap()
    }

    /// A string reaching `render_blocks` is not blocks, and it is not markup:
    /// it renders as text, so nothing in it can execute under `| safe`.
    #[test]
    fn render_blocks_filter_escapes_a_plain_string() {
        let html = render_blocks_filter(serde_json::json!(
            "Hi <script>alert(1)</script> and <img src=x onerror=alert(1)>"
        ));
        assert!(!html.contains("<script"), "a script tag survived: {html}");
        assert!(!html.contains("<img"), "an img tag survived: {html}");
        assert_eq!(
            html,
            "Hi &lt;script&gt;alert(1)&lt;/script&gt; and &lt;img src=x onerror=alert(1)&gt;"
        );
    }

    /// An array of blocks still renders exactly as `block_render` renders it
    /// (the `render_paragraph_with_inline_html` fixture).
    #[test]
    fn render_blocks_filter_renders_blocks_unchanged() {
        let html = render_blocks_filter(serde_json::json!([{
            "type": "paragraph",
            "data": { "text": "This is <b>bold</b> and <i>italic</i>." }
        }]));
        assert_eq!(html, "<p>This is <b>bold</b> and <i>italic</i>.</p>");
    }

    /// The stock templates directory.
    fn stock_templates() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../templates")
    }

    /// Every inline style in `files`, as `path:line`: a `style` attribute
    /// (any case, after whitespace, a quote or a closing brace, then optional
    /// spaces and `=`) or a `<style>` block. A Tera comment or prose that only
    /// mentions inline styles does not match. A file that cannot be read
    /// fails the caller.
    fn inline_style_attributes(files: &[std::path::PathBuf]) -> Vec<String> {
        let attribute = regex::Regex::new(r#"(?i)(?:[\s"'}]style\s*=|<style\b)"#)
            .expect("the pattern compiles");
        let mut found = Vec::new();
        for path in files {
            let bytes = std::fs::read(path)
                .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
            let text = String::from_utf8_lossy(&bytes);
            // Matched across the whole file, so an attribute alone on a
            // continuation line, or after a line break, is still found.
            for m in attribute.find_iter(&text) {
                // The line of the word itself: the match may start with a
                // newline or a multibyte space, and `style` is ASCII, so its
                // offset is always a character boundary.
                let word = m.start()
                    + m.as_str()
                        .to_ascii_lowercase()
                        .find("style")
                        .expect("every match holds the word");
                let line = text[..word].matches('\n').count() + 1;
                found.push(format!("{}:{line}", path.display()));
            }
        }
        found
    }

    /// The public user templates (every file under `templates/user/`) and
    /// the comment thread.
    fn public_user_templates() -> Vec<std::path::PathBuf> {
        fn walk(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            let entries = std::fs::read_dir(dir)
                .unwrap_or_else(|e| panic!("cannot read {}: {e}", dir.display()));
            for entry in entries {
                let path = entry
                    .unwrap_or_else(|e| panic!("cannot read an entry of {}: {e}", dir.display()))
                    .path();
                if path.is_dir() {
                    walk(&path, out);
                } else {
                    out.push(path);
                }
            }
        }
        let templates = stock_templates();
        let mut files = Vec::new();
        walk(&templates.join("user"), &mut files);
        files.push(templates.join("elements/comments.html"));
        files
    }

    /// BG27a: no public user template and not the comment thread carries an
    /// inline `style=`. Their look comes from classes in `static/css/base.css`
    /// driven by custom properties, so a theme restyles them; an inline value
    /// (`color: #777`, a computed indent) ignores every theme and failed
    /// contrast. A script shows and hides with the `hidden` attribute.
    #[test]
    fn no_public_user_template_or_comment_thread_has_an_inline_style() {
        let files = public_user_templates();
        assert!(
            files.iter().any(|f| f.ends_with("user/login.html")),
            "the user templates are not where this test looks: {files:?}"
        );
        let found = inline_style_attributes(&files);
        assert!(
            found.is_empty(),
            "an inline style= attribute in a public user template or the comment \
             thread; use a class in static/css/base.css (docs/design/themes.md, \
             \"Stock CSS split\"), and the hidden attribute for what a script \
             shows:\n{}",
            found.join("\n")
        );
    }

    /// The scan behind that guard finds an attribute in any case, on a line
    /// of its own and with spaces around `=`, and skips prose about styles.
    #[test]
    fn the_inline_style_scan_finds_every_form_of_the_attribute() {
        let dir =
            std::env::temp_dir().join(format!("bg27a_style_{}", uuid::Uuid::now_v7().simple()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("probe.html");
        std::fs::write(
            &file,
            "{# no inline style here #}\n<p style=\"x\">\n<div\n    STYLE = \"y\">\n\
             <a data-style=\"z\">\n<b class=\"q\"style=\"w\">\n<style>p{}</style>\n\
             <i\u{a0}style=\"v\">\n<u\n style=\"t\">\n",
        )
        .unwrap();
        let found = inline_style_attributes(std::slice::from_ref(&file));
        std::fs::remove_dir_all(&dir).ok();
        let lines: Vec<&str> = found
            .iter()
            .map(|f| f.rsplit(':').next().unwrap())
            .collect();
        assert_eq!(lines, vec!["2", "4", "6", "7", "8", "10"], "{found:?}");
    }

    /// The account and login scripts show and hide with `hidden` and style
    /// with classes: none of them writes an inline style again.
    #[test]
    fn no_account_script_writes_an_inline_style() {
        let js = stock_templates().join("../static/js");
        let inline =
            regex::Regex::new(r"\.style\b\s*[.\[=]|cssText|setAttribute\(\s*.style").unwrap();
        let mut found = Vec::new();
        for name in [
            "account-recover.js",
            "account-delete.js",
            "passkeys.js",
            "passkey-login.js",
            "sessions.js",
            "api-tokens.js",
            "comment-reply.js",
            "comment-post.js",
        ] {
            let path = js.join(name);
            let text = std::fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
            for (n, line) in text.lines().enumerate() {
                if inline.is_match(line) {
                    found.push(format!("{}:{}", path.display(), n + 1));
                }
            }
        }
        assert!(
            found.is_empty(),
            "a script writes an inline style; toggle `hidden` or a class in \
             static/css/base.css instead:\n{}",
            found.join("\n")
        );
    }

    /// The comment thread with one comment at each depth in `depths`, the
    /// `n`th by `AUTHORS[n]` with id `c{n}`, placed as `render_thread` places
    /// them.
    fn render_comment_thread(depths: &[i16]) -> String {
        let engine = ThemeEngine::new(&[stock_templates()], None, Default::default()).unwrap();
        let places = crate::routes::comment::thread_places(depths);
        let mut parents: Vec<&str> = Vec::new();
        let comments: Vec<serde_json::Value> = depths
            .iter()
            .zip(places)
            .enumerate()
            .map(|(n, (&depth, (replies_follow, lists_closed)))| {
                parents.truncate(usize::try_from(depth).unwrap());
                let comment = serde_json::json!({
                    "id": format!("c{n}"),
                    "depth": depth,
                    "created": 1_764_000_000,
                    "author_name": AUTHORS[n],
                    "author_url": "",
                    "subject": if n == 0 { "The roof is on" } else { "" },
                    "body_html": "<p>Hi</p>",
                    "can_edit": false,
                    "can_delete": false,
                    "in_reply_to": parents.last(),
                    "replies_follow": replies_follow,
                    "lists_closed": lists_closed,
                });
                parents.push(AUTHORS[n]);
                comment
            })
            .collect();
        let mut ctx = tera::Context::new();
        ctx.insert("comments", &comments);
        ctx.insert("total", &comments.len());
        ctx.insert("comment_outcome", "");
        ctx.insert("can_reply", &true);
        ctx.insert("can_comment", &false);
        ctx.insert("comments_open", &true);
        ctx.insert("user_logged_in", &true);
        ctx.insert("item_id", "i1");
        ctx.insert("language_prefix", "");
        ctx.insert("comment_page", &1);
        ctx.insert("comment_pages", &1);
        ctx.insert("current_path", "/item/i1");
        ctx.insert("comment_form", "");
        engine
            .tera()
            .render("elements/comments.html", &ctx)
            .expect("the comment thread renders")
    }

    const AUTHORS: [&str; 10] = [
        "Ada", "Bruno", "Chiara", "Dario", "Elena", "Fabio", "Giulia", "Hugo", "Ines", "Jonas",
    ];

    /// The `class` attribute of the comment with id `c{n}`.
    fn comment_class(html: &str, n: usize) -> String {
        let marker = format!("id=\"comment-c{n}\"");
        let at = html
            .find(&marker)
            .unwrap_or_else(|| panic!("no comment c{n}: {html}"));
        let open = html[..at].rfind("<article").expect("the comment's article");
        let tag = &html[open..at];
        let start = tag.find("class=\"").expect("a class attribute") + 7;
        let end = start + tag[start..].find('"').expect("a closing quote");
        tag[start..end].to_string()
    }

    /// BG27a: each comment carries its depth as a class
    /// (`comment--depth-0` to `comment--depth-6`), which `base.css` indents,
    /// not an inline margin. Beyond depth 6 the reply also carries
    /// `comment--deep`, which holds the indent at depth 6.
    #[test]
    fn the_comment_depth_class_renders_for_depths_zero_to_six() {
        let html = render_comment_thread(&[0, 1, 2, 3, 4, 5, 6, 7, 9]);
        for depth in 0..=6 {
            let class = comment_class(&html, depth);
            assert_eq!(
                class,
                format!("comment comment--depth-{depth}"),
                "depth {depth}"
            );
        }
        for (n, depth) in [(7, 7), (8, 9)] {
            assert_eq!(
                comment_class(&html, n),
                format!("comment comment--depth-{depth} comment--deep"),
                "depth {depth} is capped"
            );
        }
        assert!(!html.contains("margin-left"), "no inline indent: {html}");

        // Compared with runs of white space folded to one space, so a
        // reformatted rule still matches.
        let fold = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        let css = fold(
            &std::fs::read_to_string(stock_templates().join("../static/css/base.css"))
                .expect("read base.css"),
        );
        for depth in 1..=5 {
            let rule = format!(
                ".comment--depth-{depth} {{ margin-inline-start: {}rem; }}",
                depth * 2
            );
            assert!(css.contains(&rule), "base.css has `{rule}`");
        }
        let cap = ".comment--depth-6, .comment--deep { margin-inline-start: 12rem; }";
        assert!(css.contains(cap), "base.css has `{cap}`");
        // BG27fa: below 30rem the indent stops at depth 3, and the comment
        // says whom it answers instead.
        let phone = "@media (max-width: 30rem) { .comment--depth-4, .comment--depth-5, \
                     .comment--depth-6, .comment--deep { margin-inline-start: 6rem; } \
                     .comment__in-reply-to { display: block; } }";
        assert!(css.contains(phone), "base.css has `{phone}`");
        assert_eq!(
            css.matches(".comment--depth-").count(),
            10,
            "only the depth 0 colour, the six indent rules and the phone cap name a depth \
             class, so nothing later overrides an indent"
        );
    }

    /// The tags of `html` that shape a thread, as a tree: which comment each
    /// comment's `li` sits in (`None` at the top), how many lists deep it is,
    /// and the article's own markup.
    fn thread_tree(html: &str) -> Vec<(String, Option<String>, usize, String)> {
        enum Open {
            List,
            Item(Option<String>),
        }
        let mut stack: Vec<Open> = Vec::new();
        let mut found = Vec::new();
        for (at, _) in html.match_indices('<') {
            let tag = &html[at + 1..];
            let name: String = tag
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '/')
                .collect();
            match name.as_str() {
                "ol" => stack.push(Open::List),
                "li" => stack.push(Open::Item(None)),
                "/ol" | "/li" => {
                    stack.pop().expect("a closing tag that matches");
                }
                "article" => {
                    let id = tag["article".len()..]
                        .split("id=\"comment-")
                        .nth(1)
                        .and_then(|rest| rest.split('"').next())
                        .expect("an id")
                        .to_string();
                    let mut items = stack.iter().rev().filter_map(|open| match open {
                        Open::Item(id) => Some(id),
                        Open::List => None,
                    });
                    assert!(items.next().is_some(), "{id} is in a list item");
                    let parent = items.next().cloned().flatten();
                    let lists = stack.iter().filter(|o| matches!(o, Open::List)).count();
                    if let Some(Open::Item(own)) = stack.last_mut() {
                        *own = Some(id.clone());
                    }
                    let end = at + tag.find("</article>").expect("the article closes");
                    found.push((id, parent, lists, html[at..end].to_string()));
                }
                _ => {}
            }
        }
        assert!(stack.is_empty(), "every list closes: {html}");
        found
    }

    /// BG27fa: a thread is nested lists, each reply in an `ol` inside its
    /// parent's `li`, so a screen reader announces how deep it is. Each
    /// comment has one heading, `h(3 + depth)` up to `h6`, holding its author,
    /// its time and its subject; the Reply link's name says whom it answers;
    /// from depth 4 the comment says so in text too.
    #[test]
    fn a_thread_is_nested_lists_with_one_heading_per_comment() {
        let depths = [0, 1, 2, 3, 4, 5, 6, 7, 1, 0];
        let html = render_comment_thread(&depths);
        assert!(
            html.contains("<ol class=\"comments__list\" role=\"list\">"),
            "{html}"
        );
        let tree = thread_tree(&html);
        let parents = [
            None,
            Some(0),
            Some(1),
            Some(2),
            Some(3),
            Some(4),
            Some(5),
            Some(6),
            Some(0),
            None,
        ];
        assert_eq!(tree.len(), depths.len(), "{html}");
        for (n, (id, parent, lists, article)) in tree.iter().enumerate() {
            let depth = depths[n];
            assert_eq!(id, &format!("c{n}"));
            assert_eq!(
                parent.as_deref(),
                parents[n].map(|p| format!("c{p}")).as_deref(),
                "the parent of c{n}"
            );
            assert_eq!(
                *lists,
                usize::try_from(depth).unwrap() + 1,
                "c{n}'s list level"
            );
            assert!(
                article.contains(&format!("comment--depth-{depth}")),
                "c{n} keeps its depth class: {article}"
            );

            let level = (3 + depth).min(6);
            assert_eq!(article.matches("<h").count(), 1, "one heading: {article}");
            let open = format!("<h{level} class=\"comment__heading\">");
            let start = article
                .find(&open)
                .unwrap_or_else(|| panic!("{open} in {article}"));
            let heading = &article[start..article.find(&format!("</h{level}>")).unwrap()];
            assert!(heading.contains(AUTHORS[n]), "the author: {heading}");
            assert!(heading.contains("<time"), "the time: {heading}");
            if n == 0 {
                assert!(heading.contains("The roof is on"), "the subject: {heading}");
            }

            assert!(
                article.contains(&format!(
                    "class=\"comment__reply-link\" data-parent-id=\"c{n}\" \
                     aria-label=\"Reply to {}\"",
                    AUTHORS[n]
                )),
                "c{n}'s Reply link names its author: {article}"
            );
            let answers = parents[n].map(|p| format!("In reply to {}", AUTHORS[p]));
            match answers {
                Some(text) if depth >= 4 => {
                    let said = article
                        .find(&text)
                        .unwrap_or_else(|| panic!("{text}: {article}"));
                    let body = article.find("comment__body").unwrap();
                    assert!(said < body, "above the body: {article}");
                }
                _ => assert!(!article.contains("In reply to"), "c{n}: {article}"),
            }
        }
    }

    /// BG27fa: the comment pages show one comment with the same one heading,
    /// one level under the heading it sits beneath.
    #[test]
    fn the_single_comment_heading_holds_author_time_and_subject() {
        let engine = ThemeEngine::new(&[stock_templates()], None, Default::default()).unwrap();
        // A site's own comment-page.html sets no level: 2.
        for (level, expected) in [(Some(2), "h2"), (Some(3), "h3"), (None, "h2")] {
            let mut ctx = tera::Context::new();
            ctx.insert(
                "shown",
                &serde_json::json!({
                    "id": "c1", "author_name": "Ada", "created": 1_764_000_000,
                    "subject": "The roof is on", "body_html": "<p>Hi</p>",
                }),
            );
            ctx.insert("shown_class", "");
            if let Some(level) = level {
                ctx.insert("shown_heading", &level);
            }
            let html = engine
                .tera()
                .render("elements/comment-single.html", &ctx)
                .expect("one comment renders");
            let open = format!("<{expected} class=\"comment__heading\">");
            let start = html
                .find(&open)
                .unwrap_or_else(|| panic!("{open} in {html}"));
            let heading = &html[start..html.find(&format!("</{expected}>")).unwrap()];
            for part in ["Ada", "<time", "The roof is on"] {
                assert!(heading.contains(part), "{part} in {heading}");
            }
            assert_eq!(html.matches("<h").count(), 1, "{html}");
        }
    }

    /// BG27a: rules a theme that keeps the stock `page.html` and `site-nav.js`
    /// depends on are kernel rules: they sit in `base.css`, which every theme
    /// links, and not only in the stock look, which only the stock theme links.
    #[test]
    fn page_layout_and_menu_state_rules_are_in_the_kernel_sheet() {
        let fold = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ");
        let read = |name: &str| {
            fold(
                &std::fs::read_to_string(stock_templates().join(format!("../static/css/{name}")))
                    .unwrap_or_else(|e| panic!("read {name}: {e}")),
            )
        };
        let base = read("base.css");
        let stock = read("theme.css");
        for rule in [
            ".page-layout { display: flex;",
            ".page-layout__main { flex: 1 1 20rem;",
            ".page-layout__sidebar { width: var(--sidebar-width);",
            ".site-nav.site-nav--closed { display: none; }",
            ".field-field_body .field__label, .field-field_content .field__label { display: none; }",
            ".search-form.form { display: flex;",
        ] {
            assert!(base.contains(rule), "base.css has `{rule}`");
        }
        for selector in [".page-layout", ".field-field_body", ".search-form.form"] {
            assert!(
                !stock.contains(selector),
                "`{selector}` is a kernel rule and lives only in base.css"
            );
        }
    }

    /// BG27a: `base.html` links the stock look (`theme.css`) only when the
    /// stock theme renders; a theme that keeps the stock `base.html` gets
    /// `base.css` without it.
    #[test]
    fn theme_css_is_linked_only_by_the_stock_theme() {
        let themes_root =
            std::env::temp_dir().join(format!("bg27a_themes_{}", uuid::Uuid::now_v7().simple()));
        let dir = themes_root.join("plainer");
        std::fs::create_dir_all(dir.join("templates")).unwrap();
        let info = super::super::registry::ThemeInfo {
            machine_name: "plainer".into(),
            name: "Plainer".into(),
            description: String::new(),
            screenshot: None,
            dir: Some(dir.clone()),
            ..Default::default()
        };
        let stock = stock_templates();
        let engine = ThemeEngine::new(std::slice::from_ref(&stock), None, Default::default())
            .unwrap()
            .with_themes(vec![info], std::slice::from_ref(&stock), None);

        let mut ctx = tera::Context::new();
        ctx.insert("messages", &Vec::<String>::new());
        ctx.insert("content", "");
        // Inside a request's render scope: outside one every render is
        // stock (themes part (b)).
        let render = |engine: &ThemeEngine| {
            tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap()
                .block_on(scope_request("/", async {
                    engine.tera().render("base.html", &ctx).unwrap()
                }))
        };

        let stock_html = render(&engine);
        assert!(
            stock_html.contains("/static/css/base.css?v="),
            "{stock_html}"
        );
        assert!(stock_html.contains("/static/css/theme.css"), "{stock_html}");

        engine.set_active(ActiveThemes {
            default: "plainer".into(),
            admin: "stock".into(),
        });
        let theme_html = render(&engine);
        std::fs::remove_dir_all(&themes_root).ok();
        assert!(
            theme_html.contains("/static/css/base.css?v="),
            "{theme_html}"
        );
        assert!(
            !theme_html.contains("/static/css/theme.css"),
            "a non-stock theme does not get the stock look: {theme_html}"
        );
    }
}
