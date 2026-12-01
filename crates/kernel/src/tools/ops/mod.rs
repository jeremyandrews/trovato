//! The ten operations this part registers as kernel tools (B419a step 6):
//! the JSON API and MCP server both reach them through
//! [`crate::tools::invoke`] rather than their own copies.

mod categories;
mod content_types;
mod gather;
mod items;
mod search;

use crate::pagination::{PageParams, Window};
use crate::tools::ToolDef;

/// Every tool the kernel registers at boot.
pub(crate) fn all() -> Vec<ToolDef> {
    let mut tools = Vec::new();
    tools.extend(items::definitions());
    tools.push(search::definition());
    tools.push(content_types::definition());
    tools.extend(categories::definitions());
    tools.push(gather::definition());
    tools
}

/// Parse a UUID the way every one of these tools' id parameters does.
pub(super) fn parse_uuid(s: &str) -> anyhow::Result<uuid::Uuid> {
    s.parse::<uuid::Uuid>()
        .map_err(|_| anyhow::anyhow!("invalid id: {s}"))
}

/// The page a tool's `page`/`per_page` (or `limit`/`offset`) asks for, by the
/// kernel's one rule ([`PageParams::window`]), the same `crate::pagination`
/// helper the kernel JSON API itself uses.
pub(super) fn window(
    page: Option<u32>,
    per_page: Option<u32>,
    limit: Option<u32>,
    offset: Option<u32>,
) -> Window {
    PageParams {
        page: page.map(i64::from),
        per_page: per_page.map(i64::from),
        limit: limit.map(i64::from),
        offset: offset.map(i64::from),
    }
    .window(20, 100)
}
