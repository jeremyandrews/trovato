//! `/sitemap-pages.xml`: the gather listing pages that have an address of
//! their own.

use std::collections::BTreeSet;

use axum::response::Response;

use super::sitemap::{render_url_entry, xml_response};
use crate::state::AppState;

/// The addresses of the gathers on this blog that have a `canonical_url`
/// with no `{argument}` segment and that `anonymous` may run, once each.
/// Gathers with arguments are not listed.
pub(super) fn listing_paths(
    state: &AppState,
    anonymous: &crate::tap::UserContext,
) -> BTreeSet<String> {
    state
        .gather()
        .list_queries()
        .into_iter()
        .filter(|query| crate::gather::authorize_gather(anonymous, query).is_ok())
        .filter_map(|query| query.display.canonical_url)
        .filter(|path| path.starts_with('/') && !path.contains('{'))
        .collect()
}

/// The listing pages as a `<urlset>`, with no `<lastmod>`: a gather has no
/// change time of its own.
#[doc(hidden)]
pub async fn pages_xml(state: &AppState) -> Response {
    let anonymous = crate::routes::helpers::anonymous_user_context(state).await;
    let base_url = state.base_url();
    let default_prefix = state.languages().prefix(&state.default_language());

    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str("<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n");
    for path in listing_paths(state, &anonymous) {
        xml.push_str(&render_url_entry(
            &base_url,
            &format!("{default_prefix}{path}"),
            "",
            &[],
        ));
    }
    xml.push_str("</urlset>");
    xml_response(xml)
}
