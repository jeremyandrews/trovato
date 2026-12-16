//! A site's items, listed for an operator (`trovato site item list`, BG52c).
//!
//! Read only. The list is read through [`crate::models::Item::keyset_page`]
//! inside the site's scope ([`crate::tenant_scope::of_site`]), the same
//! model code and the same tenant filter a request on the site's own host
//! reads through, so another site's items never appear. Pages are keyed by
//! item id: the caller passes the last id it saw as `after`.

use anyhow::{Result, bail};
use sqlx::PgPool;
use uuid::Uuid;

use crate::models::stage::LIVE_STAGE_ID;
use crate::models::{Item, Language, UrlAlias};
use crate::tenant_scope;

/// How many items a page holds when the caller names no limit.
pub const DEFAULT_LIMIT: i64 = 100;
/// The most items one page may hold.
pub const MAX_LIMIT: i64 = 1000;

/// Which of a site's items to list, and where the page starts.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemFilter {
    /// Only items of this content type.
    pub item_type: Option<String>,
    /// Only items of this status (1 published, 0 not).
    pub status: Option<i16>,
    /// Start after this item id, the last of the page before.
    pub after: Option<Uuid>,
    /// At most this many items; [`DEFAULT_LIMIT`] when `None`.
    pub limit: Option<i64>,
}

/// One item of a site, as [`list_items`] lists it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct SiteItem {
    /// The item's id, the page key.
    pub id: Uuid,
    /// Its content type.
    #[serde(rename = "type")]
    pub item_type: String,
    /// 1 published, 0 not.
    pub status: i16,
    /// Its title.
    pub title: String,
    /// Its canonical alias on Live in the site's default language, if any.
    pub alias: Option<String>,
    /// When it last changed, a Unix timestamp.
    pub changed: i64,
}

/// A status as an operator writes it: `published` or `1`, `unpublished` or
/// `0`.
pub fn parse_status(status: &str) -> Result<i16> {
    match status.trim().to_ascii_lowercase().as_str() {
        "published" | "1" => Ok(1),
        "unpublished" | "0" => Ok(0),
        other => bail!("status {other:?} is not published, unpublished, 1 or 0"),
    }
}

/// One page of the items of the site `machine_name`, by id ascending,
/// narrowed by `filter`. A limit outside 1 to [`MAX_LIMIT`] is refused.
pub async fn list_items(
    pool: &PgPool,
    machine_name: &str,
    filter: &ItemFilter,
) -> Result<Vec<SiteItem>> {
    let limit = filter.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        bail!("--limit is from 1 to {MAX_LIMIT}");
    }
    let scope = tenant_scope::of_site(pool, machine_name).await?;
    tenant_scope::scope(scope, async {
        let items = Item::keyset_page(
            pool,
            filter.item_type.as_deref(),
            filter.status,
            filter.after,
            limit,
        )
        .await?;
        let language = Language::get_default(pool)
            .await?
            .map_or_else(|| "en".to_string(), |l| l.id);
        let sources: Vec<String> = items.iter().map(|i| format!("/item/{}", i.id)).collect();
        let mut aliases =
            UrlAlias::canonical_aliases_for(pool, &sources, LIVE_STAGE_ID, &language).await?;
        Ok(items
            .into_iter()
            .map(|item| SiteItem {
                alias: aliases.remove(&format!("/item/{}", item.id)),
                id: item.id,
                item_type: item.item_type,
                status: item.status,
                title: item.title,
                changed: item.changed,
            })
            .collect())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_status_is_a_word_or_its_number() {
        assert_eq!(parse_status("published").ok(), Some(1));
        assert_eq!(parse_status("Unpublished").ok(), Some(0));
        assert_eq!(parse_status("1").ok(), Some(1));
        assert_eq!(parse_status("0").ok(), Some(0));
        assert!(parse_status("draft").is_err());
    }
}
