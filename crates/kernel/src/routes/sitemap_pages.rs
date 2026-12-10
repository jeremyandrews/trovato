//! `/sitemap-pages.xml`: the gather listing pages that have an address of
//! their own.

use std::collections::BTreeSet;

use axum::response::{IntoResponse, Response};

use super::sitemap::{render_url_entry, xml_response};
use crate::models::stage::LIVE_STAGE_ID;
use crate::state::AppState;

/// The addresses of the gathers on this blog that have a `canonical_url`
/// with no `{argument}` segment, that `anonymous` may run, and that a URL
/// alias on this blog sends to the gather: a `canonical_url` alone does not
/// serve the page. Each address once; gathers with arguments are not listed.
pub(super) async fn listing_paths(
    state: &AppState,
    anonymous: &crate::tap::UserContext,
) -> anyhow::Result<BTreeSet<String>> {
    let candidates: Vec<(String, String)> = state
        .gather()
        .list_queries()
        .into_iter()
        .filter(|query| crate::gather::authorize_gather(anonymous, query).is_ok())
        .filter_map(|query| {
            let path = query.display.canonical_url?;
            (path.starts_with('/') && !path.contains('{'))
                .then(|| (format!("/gather/{}", query.query_id), path))
        })
        .collect();
    if candidates.is_empty() {
        return Ok(BTreeSet::new());
    }
    let sources: Vec<&str> = candidates
        .iter()
        .map(|(source, _)| source.as_str())
        .collect();
    let aliased: BTreeSet<(String, String)> = sqlx::query_as(sqlx::AssertSqlSafe(
        crate::tenant_scope::scoped_sql(
            "SELECT source, alias FROM url_alias WHERE source = ANY($1) AND stage_id = $2/*TENANT*/",
        ),
    ))
    .bind(&sources)
    .bind(LIVE_STAGE_ID)
    .fetch_all(state.db())
    .await?
    .into_iter()
    .collect();
    Ok(candidates
        .into_iter()
        .filter(|candidate| aliased.contains(candidate))
        .map(|(_, path)| path)
        .collect())
}

/// The listing pages as a `<urlset>`, with no `<lastmod>`: a gather has no
/// change time of its own.
#[doc(hidden)]
pub async fn pages_xml(state: &AppState) -> Response {
    let anonymous = crate::routes::helpers::anonymous_user_context(state).await;
    let paths = match listing_paths(state, &anonymous).await {
        Ok(paths) => paths,
        Err(e) => {
            tracing::error!(error = %e, "failed to list the sitemap's listing pages");
            return (
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                "Sitemap generation failed",
            )
                .into_response();
        }
    };
    let base_url = state.base_url();
    let default_prefix = state.languages().prefix(&state.default_language());

    let mut xml = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    xml.push_str("<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n");
    for path in paths {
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
