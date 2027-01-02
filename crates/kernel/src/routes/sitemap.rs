//! Sitemap and robots.txt routes.
//!
//! `/sitemap.xml` is a sitemap index (`sitemap_index.rs`): the item chunks
//! `/sitemap-items-<n>.xml` (`sitemap_items.rs`, at most [`SITEMAP_CHUNK`] items each,
//! one bounded query each) and `/sitemap-pages.xml` (`sitemap_pages.rs`, the gather
//! listing pages). `robots.txt` names `/sitemap.xml`.
//!
//! # Absolute addresses
//!
//! Every `<loc>` is absolute, built from `SITE_URL`. The sitemap protocol
//! requires it ("You must specify the protocol ... and a full path"), and a
//! sitemap is read with no request context to resolve a relative path against:
//! whoever fetches it may have arrived at a different host than the one the site
//! considers canonical. The same reasoning already governs `<link
//! rel="canonical">`, the Open Graph tags and the RSS feeds, which read the same
//! setting.
//!
//! # Translations
//!
//! A translated item is a page at more than one address, and the protocol's
//! answer is one `<url>` entry per address, each listing every address as an
//! `xhtml:link` alternate. The alternate set comes from
//! [`crate::routes::helpers::build_hreflang_links`], the
//! same function the item and front pages use for their `<head>` tags, so a
//! crawler cannot be told two different stories about the same page.

use super::sitemap_items::chunk_size;
pub use super::sitemap_items::{
    SITEMAP_CHECK_CHUNK, SITEMAP_CHUNK, sitemap_item_rows, sitemap_item_rows_in_chunks,
};
#[doc(hidden)]
pub use super::{
    sitemap_index::index_xml, sitemap_items::ChunkStart, sitemap_items::chunk_xml,
    sitemap_items::plain_statements, sitemap_pages::pages_xml,
};

use crate::routes::routing::get;
use axum::Router;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};

use crate::menu::MenuDefinition;
use crate::models::SiteConfig;
use crate::routes::helpers::xml_escape;
use crate::state::AppState;

/// The paths this module serves.
///
/// A plugin menu entry claiming one of these is refused at startup by
/// [`ensure_reserved_paths_unclaimed`]. These routes are kernel infrastructure
/// (see the module docs on `crate::routes::feed` for why they cannot live in a
/// plugin), and before this check a plugin claiming one reached `Router::merge`,
/// which panics on an overlapping route — a plugin taking the process down at
/// boot with axum's message rather than the kernel's.
///
/// An item chunk, `/sitemap-items-<n>.xml`, is reserved too (see `chunk_number`).
pub const RESERVED_PATHS: [&str; 5] = [
    "/sitemap.xml",
    "/sitemap-pages.xml",
    "/robots.txt",
    "/llms.txt",
    "/.well-known/webauthn",
];

/// `n` of an item chunk's file name `<n>.xml`, from 1.
fn chunk_number(file: &str) -> Option<usize> {
    let n: usize = file
        .strip_suffix(".xml")?
        .parse()
        .ok()
        .filter(|n| *n >= 1)?;
    // `007` and `+7` parse but are not the chunk's address.
    (file == format!("{n}.xml")).then_some(n)
}

/// A sitemap document: `application/xml; charset=utf-8`.
pub(super) fn xml_response(xml: String) -> Response {
    (
        axum::http::StatusCode::OK,
        [("content-type", "application/xml; charset=utf-8")],
        xml,
    )
        .into_response()
}

/// A `<lastmod>` date from a `changed` timestamp, empty when unrepresentable.
pub(super) fn lastmod(changed: i64) -> String {
    chrono::DateTime::from_timestamp(changed, 0)
        .map(|dt| dt.format("%Y-%m-%d").to_string())
        .unwrap_or_default()
}

/// Refuse at startup when a plugin menu entry claims a path this module serves.
///
/// Returns every offending (plugin, path) pair rather than the first, so one
/// restart names every collision instead of one per attempt.
pub fn reserved_path_claims(menus: &[MenuDefinition]) -> Vec<(String, String)> {
    menus
        .iter()
        .filter(|menu| {
            let path = menu.path.trim_end_matches('/');
            RESERVED_PATHS
                .iter()
                .any(|reserved| path.eq_ignore_ascii_case(reserved))
                || path
                    .to_ascii_lowercase()
                    .strip_prefix("/sitemap-items-")
                    .is_some_and(|file| chunk_number(file).is_some())
        })
        .map(|menu| (menu.plugin.clone(), menu.path.clone()))
        .collect()
}

/// Startup gate: a plugin may not serve a path of the sitemap, `/robots.txt` or `/llms.txt`.
///
/// # Errors
///
/// Names every plugin claiming a reserved path, and what to do about it.
pub fn ensure_reserved_paths_unclaimed(menus: &[MenuDefinition]) -> anyhow::Result<()> {
    let claims = reserved_path_claims(menus);
    if claims.is_empty() {
        return Ok(());
    }

    let detail = claims
        .iter()
        .map(|(plugin, path)| format!("  {plugin} declares a menu entry for {path}"))
        .collect::<Vec<_>>()
        .join("\n");

    anyhow::bail!(
        "a plugin claims a path the kernel serves and cannot yield:\n{detail}\n\
         {} are served by the kernel: the sitemap and /sitemap-items-<n>.xml render query results under \
         the stage and access filters, which plugin space has no seam onto, and /robots.txt and /llms.txt \
         are site texts the owner sets. Change the plugin's menu path, or disable the plugin.",
        RESERVED_PATHS.join(", ")
    )
}

/// One `<url>` entry, rendered.
///
/// `alternates` is empty for a page that exists in one language: a lone
/// `xhtml:link` pointing at the entry's own address says nothing and is noise in
/// every entry of a monolingual site's sitemap.
pub(super) fn render_url_entry(
    base_url: &str,
    path: &str,
    lastmod: &str,
    alternates: &[serde_json::Value],
) -> String {
    use std::fmt::Write as _;

    let mut entry = String::from("  <url>\n");
    // Infallible: writing to a String.
    let _ = writeln!(
        entry,
        "    <loc>{}</loc>",
        xml_escape(&format!("{base_url}{path}"))
    );
    if !lastmod.is_empty() {
        let _ = writeln!(entry, "    <lastmod>{}</lastmod>", xml_escape(lastmod));
    }
    for alternate in alternates {
        let (Some(lang), Some(href)) = (
            alternate.get("lang").and_then(|v| v.as_str()),
            alternate.get("href").and_then(|v| v.as_str()),
        ) else {
            continue;
        };
        let _ = writeln!(
            entry,
            "    <xhtml:link rel=\"alternate\" hreflang=\"{}\" href=\"{}\"/>",
            xml_escape(lang),
            xml_escape(&format!("{base_url}{href}"))
        );
    }
    entry.push_str("  </url>\n");
    entry
}
/// Known AI search engine crawlers and their `site_config` toggle keys.
///
/// The one source of the list: the admin site settings form
/// (`routes::admin_config`) generates one checkbox per entry, so a crawler
/// added here gets a toggle with no other change.
pub const AI_CRAWLERS: [(&str, &str); 8] = [
    ("GPTBot", "gptbot_blocked"),
    ("ChatGPT-User", "chatgpt_user_blocked"),
    ("ClaudeBot", "claudebot_blocked"),
    ("Google-Extended", "google_extended_blocked"),
    ("Bytespider", "bytespider_blocked"),
    ("CCBot", "ccbot_blocked"),
    ("PerplexityBot", "perplexitybot_blocked"),
    ("Amazonbot", "amazonbot_blocked"),
];

/// The `site_config` key for the custom robots.txt text the admin site
/// settings form saves (`routes::admin_config`).
pub const ROBOTS_TXT_CUSTOM_KEY: &str = "robots_txt_custom";

/// Generate robots.txt with AI crawler management and a sitemap reference.
///
/// Reads per-crawler block flags and custom content from `SiteConfig`, the
/// nine keys in one query rather than nine: this route serves every
/// anonymous crawler, so a query saved here is a query saved on every
/// `/robots.txt` fetch.
async fn robots_txt(State(state): State<AppState>) -> Response {
    let keys: Vec<&str> = AI_CRAWLERS
        .iter()
        .map(|(_, key)| *key)
        .chain(std::iter::once(ROBOTS_TXT_CUSTOM_KEY))
        .collect();
    let values = SiteConfig::get_many(state.db(), &keys)
        .await
        .unwrap_or_default();

    let mut sections = Vec::new();

    // AI crawler rules (managed by the site settings form)
    let mut ai_rules = String::new();
    for (agent, config_key) in &AI_CRAWLERS {
        let blocked = values
            .get(*config_key)
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        if blocked {
            use std::fmt::Write;
            // Infallible: write! to String cannot fail
            let _ = write!(ai_rules, "User-agent: {agent}\nDisallow: /\n\n");
        }
    }

    if !ai_rules.is_empty() {
        sections.push("# AI Search Engine Crawlers (managed by Trovato SEO)".to_string());
        sections.push(ai_rules);
        sections.push("# End AI Search Engine Crawlers".to_string());
        sections.push(String::new());
    }

    // Default rules
    sections.push("User-agent: *\nAllow: /".to_string());
    sections.push(String::new());

    // Custom robots.txt content from admin
    if let Some(text) = values.get(ROBOTS_TXT_CUSTOM_KEY).and_then(|v| v.as_str())
        && !text.is_empty()
    {
        sections.push(text.to_string());
        sections.push(String::new());
    }

    // Sitemap reference. Absolute for the same reason every `<loc>` is: the
    // robots.txt specification requires the sitemap address to be a full URL,
    // and a crawler reading a relative one has nothing to resolve it against.
    let base_url = state.base_url();
    sections.push(format!("Sitemap: {base_url}/sitemap.xml"));

    let body = sections.join("\n");
    (
        axum::http::StatusCode::OK,
        [("content-type", "text/plain; charset=utf-8")],
        body,
    )
        .into_response()
}

/// Serve the site's `/llms.txt`: the text of the `llms_txt` setting, as plain text.
///
/// A site answers its own text only, never the network's, the way a site's
/// front page is its own. With no text, or an empty one, the answer is 404.
async fn llms_txt(State(state): State<AppState>) -> Response {
    let read = match crate::tenant_scope::site_host_tenant() {
        Some(site) => {
            SiteConfig::get_own_for_tenant(
                state.db(),
                crate::models::site_config::LLMS_TXT_KEY,
                site,
            )
            .await
        }
        None => SiteConfig::get(state.db(), crate::models::site_config::LLMS_TXT_KEY).await,
    };
    match read {
        Ok(Some(serde_json::Value::String(text))) if !text.trim().is_empty() => (
            axum::http::StatusCode::OK,
            [("content-type", "text/plain; charset=utf-8")],
            text,
        )
            .into_response(),
        Ok(Some(_) | None) => axum::http::StatusCode::NOT_FOUND.into_response(),
        Err(e) => {
            tracing::error!(error = %e, "failed to read llms_txt");
            axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

async fn sitemap_index(State(state): State<AppState>) -> Response {
    index_xml(&state, chunk_size(&state)).await
}

async fn sitemap_pages(State(state): State<AppState>) -> Response {
    pages_xml(&state).await
}

/// `/sitemap-items-<n>.xml`; any other name under that prefix is a 404.
async fn sitemap_item_chunk(State(state): State<AppState>, Path(file): Path<String>) -> Response {
    match chunk_number(&file) {
        Some(n) => chunk_xml(&state, n, chunk_size(&state)).await,
        None => axum::http::StatusCode::NOT_FOUND.into_response(),
    }
}

/// Build the sitemap, robots.txt and llms.txt router.
pub fn router() -> Router<AppState> {
    Router::new()
        .route("/sitemap.xml", get(sitemap_index))
        .route("/sitemap-pages.xml", get(sitemap_pages))
        .route("/sitemap-items-{file}", get(sitemap_item_chunk))
        .route("/robots.txt", get(robots_txt))
        .route("/llms.txt", get(llms_txt))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::routes::helpers::{TranslationLink, build_hreflang_links};

    fn menu(plugin: &str, path: &str) -> MenuDefinition {
        MenuDefinition {
            path: path.to_string(),
            title: "Fixture".to_string(),
            plugin: plugin.to_string(),
            permission: String::new(),
            callback: String::new(),
            parent: None,
            weight: 0,
            visible: true,
            method: "GET".to_string(),
            handler_type: "page".to_string(),
            local_task: false,
            request_headers: Vec::new(),
        }
    }

    // --- absolute addresses (the sitemap protocol requires them) ---

    /// The defect: `<loc>` carried a bare path, which is not a location.
    #[test]
    fn a_loc_is_absolute() {
        let entry = render_url_entry("https://example.com", "/blog/hello", "2026-09-18", &[]);
        assert!(
            entry.contains("<loc>https://example.com/blog/hello</loc>"),
            "got {entry}"
        );
        assert!(
            !entry.contains("<loc>/blog/hello</loc>"),
            "a relative loc is what this fixes"
        );
        assert!(entry.contains("<lastmod>2026-09-18</lastmod>"));
    }

    /// A `SITE_URL` saved with a trailing slash must not produce a doubled one:
    /// `https://example.com//blog` is a different URL to a crawler.
    #[test]
    fn the_base_url_never_doubles_the_slash() {
        // The base a single site's sitemap is rendered under
        // (`AppState::base_url` outside a site).
        let base = |site_url| crate::tenant_scope::base_url_for(site_url, None);
        assert_eq!(base("https://example.com/sub/"), "https://example.com/sub");
        let entry = render_url_entry(&base("https://example.com/"), "/blog", "", &[]);
        assert!(
            entry.contains("<loc>https://example.com/blog</loc>"),
            "got {entry}"
        );
    }

    /// An alias may legitimately contain an `&`, and an unescaped one makes the
    /// whole document unparseable rather than one entry wrong.
    #[test]
    fn an_alias_with_xml_syntax_is_escaped() {
        let entry = render_url_entry("https://example.com", "/r&d?a=1&b=2", "", &[]);
        assert!(entry.contains("/r&amp;d?a=1&amp;b=2"), "got {entry}");
        assert!(!entry.contains("?a=1&b=2"));
    }

    /// An item with no lastmod (an unrepresentable timestamp) emits no empty
    /// element rather than one a validator rejects.
    #[test]
    fn an_absent_lastmod_is_omitted() {
        let entry = render_url_entry("https://example.com", "/blog", "", &[]);
        assert!(!entry.contains("<lastmod>"), "got {entry}");
    }

    // --- translations ---

    /// A translated item is a page at more than one address, and each address
    /// names the whole set — including `x-default`, which is what
    /// `build_hreflang_links` adds.
    #[test]
    fn a_translated_entry_carries_absolute_alternates() {
        let translations = vec![
            TranslationLink {
                language: "en".to_string(),
                path: "/blog/hello".to_string(),
            },
            TranslationLink {
                language: "it".to_string(),
                path: "/it/blog/hello".to_string(),
            },
        ];
        let alternates = build_hreflang_links(&translations, "en");
        let entry = render_url_entry(
            "https://example.com",
            "/it/blog/hello",
            "2026-09-18",
            &alternates,
        );

        assert!(entry.contains("<loc>https://example.com/it/blog/hello</loc>"));
        assert!(entry.contains(
            "<xhtml:link rel=\"alternate\" hreflang=\"en\" href=\"https://example.com/blog/hello\"/>"
        ), "got {entry}");
        assert!(entry.contains(
            "<xhtml:link rel=\"alternate\" hreflang=\"it\" href=\"https://example.com/it/blog/hello\"/>"
        ), "got {entry}");
        assert!(
            entry.contains("hreflang=\"x-default\" href=\"https://example.com/blog/hello\""),
            "x-default points at the default language: {entry}"
        );
        assert!(
            !entry.contains("href=\"/blog/hello\""),
            "an alternate href is absolute too"
        );
    }

    /// A monolingual site's sitemap gets no alternates: a lone `xhtml:link`
    /// pointing at the entry's own address says nothing.
    #[test]
    fn a_single_language_entry_has_no_alternates() {
        let entry = render_url_entry("https://example.com", "/blog", "2026-09-18", &[]);
        assert!(!entry.contains("xhtml:link"), "got {entry}");
    }

    // --- reserved paths ---

    /// The behaviour that is kept: a plugin cannot serve `/sitemap.xml`. What
    /// changed is that it is refused with a message naming the plugin instead of
    /// panicking inside `Router::merge`.
    #[test]
    fn a_plugin_claiming_sitemap_is_refused_at_startup() {
        let menus = vec![menu("some_plugin", "/sitemap.xml")];
        let error = ensure_reserved_paths_unclaimed(&menus)
            .expect_err("a plugin claiming /sitemap.xml must be refused");
        let message = error.to_string();
        assert!(message.contains("some_plugin"), "got {message}");
        assert!(message.contains("/sitemap.xml"), "got {message}");
    }

    #[test]
    fn a_plugin_claiming_robots_txt_is_refused_at_startup() {
        let menus = vec![menu("some_plugin", "/robots.txt")];
        assert!(ensure_reserved_paths_unclaimed(&menus).is_err());
    }

    /// Every collision is named at once, so one restart is enough to see them
    /// all.
    #[test]
    fn every_reserved_claim_is_named() {
        let menus = vec![menu("one", "/sitemap.xml"), menu("two", "/robots.txt")];
        let message = ensure_reserved_paths_unclaimed(&menus)
            .expect_err("both claims refused")
            .to_string();
        assert!(message.contains("one"), "got {message}");
        assert!(message.contains("two"), "got {message}");
    }

    /// A trailing slash or different case is the same claim; a path that merely
    /// starts with a reserved one is not.
    #[test]
    fn reserved_matching_is_on_the_whole_path() {
        assert_eq!(reserved_path_claims(&[menu("p", "/sitemap.xml/")]).len(), 1);
        assert_eq!(reserved_path_claims(&[menu("p", "/Sitemap.XML")]).len(), 1);
        assert!(reserved_path_claims(&[menu("p", "/sitemap.xml.gz")]).is_empty());
        assert!(reserved_path_claims(&[menu("p", "/api/sitemap.xml")]).is_empty());
    }

    /// The index, the listing pages and every item chunk are the kernel's.
    #[test]
    fn every_sitemap_document_is_reserved() {
        for path in [
            "/sitemap-pages.xml",
            "/sitemap-items-1.xml",
            "/Sitemap-Items-120.xml",
        ] {
            assert_eq!(reserved_path_claims(&[menu("p", path)]).len(), 1, "{path}");
        }
        for path in [
            "/sitemap-items-0.xml",
            "/sitemap-items-x.xml",
            "/sitemap-items-1.xml.gz",
        ] {
            assert!(
                reserved_path_claims(&[menu("p", path)]).is_empty(),
                "{path}"
            );
        }
    }

    #[test]
    fn an_ordinary_plugin_menu_is_not_refused() {
        let menus = vec![menu("blog", "/blog"), menu("api", "/api/things")];
        assert!(ensure_reserved_paths_unclaimed(&menus).is_ok());
    }

    #[test]
    fn ai_crawlers_list_is_complete() {
        // Ensure we track all major AI crawlers
        assert_eq!(AI_CRAWLERS.len(), 8, "Should track 8 AI crawlers");

        let names: Vec<&str> = AI_CRAWLERS.iter().map(|(name, _)| *name).collect();
        assert!(names.contains(&"GPTBot"));
        assert!(names.contains(&"ChatGPT-User"));
        assert!(names.contains(&"ClaudeBot"));
        assert!(names.contains(&"Google-Extended"));
        assert!(names.contains(&"Bytespider"));
        assert!(names.contains(&"CCBot"));
        assert!(names.contains(&"PerplexityBot"));
        assert!(names.contains(&"Amazonbot"));
    }
}
