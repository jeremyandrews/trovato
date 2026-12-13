//! Site configuration and recent items resources.
//!
//! - `trovato://site-config` — public site settings
//! - `trovato://recent-items` — 20 most recent published items

use rmcp::ErrorData as McpError;
use rmcp::model::*;

use crate::models::SiteConfig;
use crate::state::AppState;
use crate::tap::UserContext;

use crate::mcp::support::to_json;

/// Read public site configuration.
pub async fn read_site_config(state: &AppState) -> Result<ReadResourceResult, McpError> {
    let site_name =
        SiteConfig::get_for_tenant(state.db(), "site_name", crate::tenant_scope::write_tenant())
            .await
            .ok()
            .flatten()
            .and_then(|v| v.as_str().map(|s| s.to_string()))
            .unwrap_or_else(|| "Trovato".to_string());

    let slogan = SiteConfig::get_for_tenant(
        state.db(),
        "site_slogan",
        crate::tenant_scope::write_tenant(),
    )
    .await
    .ok()
    .flatten()
    .and_then(|v| v.as_str().map(|s| s.to_string()))
    .unwrap_or_default();

    let language = state.default_language().to_string();

    let config = serde_json::json!({
        "site_name": site_name,
        "slogan": slogan,
        "default_language": language,
    });

    let json = to_json(&config)?;

    Ok(ReadResourceResult::new(vec![ResourceContents::text(
        json,
        "trovato://site-config",
    )]))
}

/// Read the 20 most recently published items the caller may view.
///
/// [`ItemService::recent_published_for`](crate::content::ItemService::recent_published_for)
/// applies the group rules in its query; for a caller holding `access
/// content` that query is the whole answer (the item check's published fast
/// path, which no plugin can deny), and for any other caller each item is
/// checked before it is listed.
pub async fn read_recent_items(
    state: &AppState,
    user_ctx: &UserContext,
) -> Result<ReadResourceResult, McpError> {
    let items = state
        .items()
        .recent_published_for(user_ctx, 20)
        .await
        .map_err(crate::mcp::support::internal_err)?;

    let summaries: Vec<serde_json::Value> = items
        .iter()
        .map(|item| {
            serde_json::json!({
                "id": item.id,
                "title": item.title,
                "type": item.item_type,
                "created": item.created,
                "changed": item.changed,
            })
        })
        .collect();

    let json = to_json(&summaries)?;

    Ok(ReadResourceResult::new(vec![ResourceContents::text(
        json,
        "trovato://recent-items",
    )]))
}
