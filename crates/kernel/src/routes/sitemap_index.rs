//! `/sitemap.xml`: the sitemap index, one `<sitemap>` per item chunk and one
//! for the listing pages.

use axum::response::{IntoResponse, Response};

use super::sitemap::{lastmod, xml_response};
use super::{sitemap_items as items, sitemap_pages as pages};
use crate::routes::helpers::xml_escape;
use crate::state::AppState;

/// The index for item chunks of `size`. Each chunk's `<lastmod>` is the
/// `changed` of its newest item when the boundary list was built.
#[doc(hidden)]
pub async fn index_xml(state: &AppState, size: usize) -> Response {
    let size = size.max(1);
    let starts = match items::chunk_starts(state, size).await {
        Ok(starts) => starts,
        Err(e) => {
            tracing::error!(error = %e, "failed to list the sitemap's item chunks");
            return (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "Sitemap generation failed",
            )
                .into_response();
        }
    };
    let anonymous = crate::routes::helpers::anonymous_user_context(state).await;
    let has_pages = match pages::listing_paths(state, &anonymous).await {
        Ok(paths) => !paths.is_empty(),
        Err(e) => {
            tracing::warn!(error = %e, "failed to list the sitemap's listing pages");
            false
        }
    };
    let base_url = state.base_url();

    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str("<sitemapindex xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n");
    let mut entry = |path: String, lastmod: String| {
        xml.push_str(&format!(
            "  <sitemap>\n    <loc>{}</loc>\n",
            xml_escape(&format!("{base_url}{path}"))
        ));
        if !lastmod.is_empty() {
            xml.push_str(&format!("    <lastmod>{lastmod}</lastmod>\n"));
        }
        xml.push_str("  </sitemap>\n");
    };
    for (i, start) in starts.iter().enumerate() {
        entry(
            format!("/sitemap-items-{}.xml", i + 1),
            lastmod(start.changed),
        );
    }
    if has_pages {
        entry("/sitemap-pages.xml".to_string(), String::new());
    }
    xml.push_str("</sitemapindex>");
    xml_response(xml)
}
