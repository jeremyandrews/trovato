//! A config set imported into, or exported from, one blog (hosted tenancy,
//! BG43a, `docs/design/hosted-tenancy.md`): which config entity types a blog
//! holds, and which blog holds each stored id.
//!
//! `trovato config import|export --blog` runs in the blog's
//! [`crate::tenant_scope`]; [`super::yaml`] asks [`network_only`] what to
//! skip and [`holders`] whose rows an id names.

use std::collections::HashSet;

use anyhow::{Context, Result};
use sqlx::PgPool;
use uuid::Uuid;

use super::{ConfigEntity, ConfigStorage, entity_types};
use crate::models::tenant::DEFAULT_TENANT_ID;

/// Why a config entity type is the network's alone, `None` for a type a
/// blog holds its own rows of. Every type in
/// [`super::yaml::ENTITY_TYPE_ORDER`] is decided here; a plugin table is the
/// network's when it has no `tenant_id` ([`plugin_table_is_per_blog`]).
pub fn network_only(entity_type: &str) -> Option<&'static str> {
    match entity_type {
        entity_types::PLUGIN_STATUS => Some(
            "plugins are enabled for a blog with `trovato blog plugin enable`, never by its config",
        ),
        entity_types::ROLE => Some(
            "config roles are the network's; a blog's own roles are made with `trovato blog role`",
        ),
        entity_types::LANGUAGE => Some("languages are the network's"),
        entity_types::STAGE => Some("stages are the network's"),
        entity_types::LENS => Some("display lenses are keyed by type name alone, so the network's"),
        entity_types::SEARCH_FIELD_CONFIG => {
            Some("search field configurations are keyed by type name alone, so the network's")
        }
        entity_types::VOTE_KIND => Some("vote kinds are the network's"),
        _ => None,
    }
}

/// The scope `trovato config import|export --blog <machine_name>` runs in:
/// the blog's own. A name no blog has, and the network's own site (whose
/// config the commands without `--blog` handle), are refused naming it.
pub async fn scope(pool: &PgPool, machine_name: &str) -> Result<crate::tenant_scope::Scope> {
    let scope = crate::tenant_scope::of_blog(pool, machine_name).await?;
    if scope.network_host {
        anyhow::bail!(
            "'{machine_name}' is the network's own site, not a blog: run the command without --blog"
        );
    }
    Ok(scope)
}

/// Why a variable is not a blog's to hold, `None` for one it may: the keys a
/// blog's own settings hold ([`crate::models::SiteConfig::blog_role_may_write`]).
pub fn variable_not_per_blog(key: &str) -> Option<&'static str> {
    (!crate::models::SiteConfig::blog_role_may_write(key))
        .then_some("this setting is not one a blog holds; it is the network's")
}

/// Whether a plugin's config table names its blog in `tenant_id`.
pub async fn plugin_table_is_per_blog(pool: &PgPool, table: &str) -> Result<bool> {
    Ok(super::plugin_config::table_shape(pool, table)
        .await?
        .is_some_and(|shape| shape.columns.iter().any(|c| c == "tenant_id")))
}

/// For a per blog type, the statement listing every stored row of the keys
/// in `$1` with the blog holding it (`NULL` for the network's), and whether
/// the type is keyed per blog, so that another blog's row of the same key is
/// a row of its own rather than this one.
fn holders_sql(entity_type: &str) -> Option<(&'static str, bool)> {
    let sql = match entity_type {
        entity_types::ITEM_TYPE => {
            return Some((
                "SELECT type, tenant_id FROM blog_item_type WHERE type = ANY($1) \
                 UNION ALL SELECT type, NULL FROM item_type WHERE type = ANY($1)",
                true,
            ));
        }
        entity_types::TEXT_FORMAT => {
            return Some((
                "SELECT format, tenant_id FROM blog_text_format WHERE format = ANY($1) \
                 UNION ALL SELECT format, NULL FROM text_format WHERE format = ANY($1)",
                true,
            ));
        }
        entity_types::CATEGORY => "SELECT id, tenant_id FROM category WHERE id = ANY($1)",
        entity_types::TAG => {
            "SELECT id::text, tenant_id FROM category_tag WHERE id::text = ANY($1)"
        }
        entity_types::GATHER_QUERY => {
            "SELECT query_id, tenant_id FROM gather_query WHERE query_id = ANY($1)"
        }
        entity_types::URL_ALIAS => {
            "SELECT id::text, tenant_id FROM url_alias WHERE id::text = ANY($1)"
        }
        entity_types::FILE => {
            "SELECT id::text, tenant_id FROM file_managed WHERE id::text = ANY($1)"
        }
        entity_types::ITEM => "SELECT id::text, tenant_id FROM item WHERE id::text = ANY($1)",
        // A translation is its item's, stored or not yet.
        entity_types::ITEM_TRANSLATION => {
            "SELECT k, i.tenant_id FROM unnest($1::text[]) AS k \
             JOIN item i ON i.id::text = split_part(k, '.', 1)"
        }
        entity_types::TILE => "SELECT id::text, tenant_id FROM tile WHERE id::text = ANY($1)",
        entity_types::MENU_LINK => {
            "SELECT id::text, tenant_id FROM menu_link WHERE id::text = ANY($1)"
        }
        _ => return None,
    };
    Some((sql, false))
}

/// Which of `keys` of `entity_type` are stored on `blog`, and which are held
/// by another blog or the network, so that no import into `blog` writes
/// them. A type with no such rows (a variable, keyed by blog) holds neither.
pub async fn holders(
    storage: &dyn ConfigStorage,
    pool: &PgPool,
    entity_type: &str,
    blog: Uuid,
    keys: &[String],
) -> Result<Holders> {
    let rows: Vec<(String, Option<Uuid>)> = if let Some((sql, keyed_per_blog)) =
        holders_sql(entity_type)
    {
        let rows: Vec<(String, Option<Uuid>)> = sqlx::query_as(sql)
            .bind(keys)
            .fetch_all(pool)
            .await
            .with_context(|| format!("failed to read which blogs hold these {entity_type} rows"))?;
        rows.into_iter()
            .filter(|(_, holder)| !keyed_per_blog || holder.is_none_or(|h| h == blog))
            .collect()
    } else if storage
        .plugins()
        .is_some_and(|p| p.owner(entity_type).is_some())
    {
        storage
            .list(entity_type, None)
            .await?
            .into_iter()
            .filter_map(|entity| match entity {
                ConfigEntity::PluginRow(row) => {
                    let holder = row
                        .row
                        .get("tenant_id")
                        .and_then(|t| t.as_str())
                        .and_then(|t| t.parse().ok());
                    Some((row.id, holder))
                }
                _ => None,
            })
            .collect()
    } else {
        Vec::new()
    };
    let mut holders = Holders::default();
    for (key, holder) in rows {
        match holder {
            Some(holder) if holder == blog => holders.own.insert(key),
            Some(holder) if holder != DEFAULT_TENANT_ID => holders.other_blog.insert(key),
            _ => holders.network.insert(key),
        };
    }
    Ok(holders)
}

/// What [`holders`] found.
#[derive(Debug, Default)]
pub struct Holders {
    /// Keys stored on the blog.
    pub own: HashSet<String>,
    /// Keys stored on the network, which every blog sees.
    pub network: HashSet<String>,
    /// Keys stored on another blog.
    pub other_blog: HashSet<String>,
}

/// The machine names, of `names`, that a tile of another blog or the
/// network holds: tile machine names are unique across every blog.
pub async fn tile_names_held_elsewhere(
    pool: &PgPool,
    blog: Uuid,
    names: &[String],
) -> Result<HashSet<String>> {
    let held: Vec<String> = sqlx::query_scalar(
        "SELECT machine_name FROM tile WHERE machine_name = ANY($1) AND tenant_id <> $2",
    )
    .bind(names)
    .bind(blog)
    .fetch_all(pool)
    .await
    .context("failed to read which blogs hold these tile machine names")?;
    Ok(held.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every kernel config type has a blog policy: the network's alone, a
    /// per blog type whose stored rows name their blog, or a variable, keyed
    /// by blog. A type added without one fails here.
    #[test]
    fn every_config_type_has_a_blog_policy() {
        for entity_type in super::super::yaml::ENTITY_TYPE_ORDER {
            assert!(
                network_only(entity_type).is_some()
                    || holders_sql(entity_type).is_some()
                    || *entity_type == entity_types::VARIABLE,
                "{entity_type} has no blog policy in config_storage::blog"
            );
        }
    }
}
