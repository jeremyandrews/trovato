//! `content_search`: full-text search over [`crate::search::SearchService`].

use serde::Deserialize;

use crate::models::stage::LIVE_STAGE_ID;
use crate::pagination::Page;
use crate::search::{MAX_QUERY_LENGTH, SearchResult};
use crate::tools::{Effect, ToolDef};

use super::window;

/// What `content_search` takes.
#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct ContentSearchInput {
    /// Search query string (max 1000 characters).
    pub query: String,
    /// Page number (1-indexed, default: 1).
    pub page: Option<u32>,
    /// Results per page (default: 20, max: 100).
    pub per_page: Option<u32>,
    /// Alias of `per_page`.
    pub limit: Option<u32>,
    /// Results to skip; alias of `page`.
    pub offset: Option<u32>,
}

pub(super) fn definition() -> ToolDef {
    ToolDef::builder::<ContentSearchInput, Page<SearchResult>>(
        "content_search",
        "Search content",
        "Full-text search across all published content. Returns matching items with \
         relevance scores and text snippets highlighting matches.",
    )
    .effect(Effect::Read)
    .idempotent(true)
    .permission("access content")
    .execute(|ctx, input: ContentSearchInput| async move {
        let query = input.query.trim();
        if query.is_empty() {
            anyhow::bail!("query cannot be empty");
        }
        if query.len() > MAX_QUERY_LENGTH {
            anyhow::bail!("query exceeds maximum length of {MAX_QUERY_LENGTH} characters");
        }
        let window = window(input.page, input.per_page, input.limit, input.offset);

        // The same visibility rule `/search` and the hand-written MCP tool
        // this replaces use (B248): the total and the rows come from the
        // same predicate.
        let visibility = ctx
            .state
            .items()
            .search_visibility(&ctx.principal, &[LIVE_STAGE_ID])
            .await;

        // Unrecorded: search analytics counts what visitors type into the
        // site's search, and a tool call is not that.
        let mut results = ctx
            .state
            .search()
            .search_unrecorded(query, &visibility, window.per_page, window.offset)
            .await?;

        // FR-8 Story 3.7 — route result rows through the shared access seam:
        // drop items this viewer cannot see and redact restricted-field
        // snippets.
        results.results = ctx
            .state
            .items()
            .filter_search_results(results.results, &ctx.principal)
            .await;

        Ok(Page::new(
            results.results,
            u64::try_from(results.total).unwrap_or(0),
            window,
        ))
    })
    .build()
}
