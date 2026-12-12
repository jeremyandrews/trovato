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

/// Why a variable is not a blog's to hold, `None` for one it may (BG52a):
///
/// - the keys of [`crate::models::site_config::BLOG_CONFIG_KEYS`], its name,
///   slogan and front page;
/// - the keys a blog role may write
///   ([`crate::models::SiteConfig::blog_role_may_write`]), its theme choice
///   and theme settings;
/// - `plugin.<plugin>.<key>` of a plugin in `runs`, the plugins the blog
///   runs ([`plugins_run_by`]); a variable of any other plugin is refused
///   naming the plugin.
///
/// Every other key is the network's, and so is every secret
/// ([`super::SECRET_VARIABLE_KEYS`]), even of a plugin the blog runs: a
/// config set carries a secret only as an `env:` reference, which is never
/// resolved for a blog, and the import's secret check reads the network's
/// row, so a blog's secret could neither be loaded nor round trip.
pub fn variable_not_per_blog(key: &str, runs: &HashSet<String>) -> Option<String> {
    if super::SECRET_VARIABLE_KEYS.contains(&key) {
        return Some(
            "a secret stays the network's: a config set carries it only as an `env:` \
             reference, which is never resolved for a blog"
                .to_string(),
        );
    }
    if let Some(plugin) = plugin_of_variable(key) {
        return (!runs.contains(plugin)).then(|| {
            format!(
                "the blog does not run plugin '{plugin}', so its settings stay the network's \
                 (enable it on the blog with `trovato blog plugin enable` first)"
            )
        });
    }
    (!crate::models::site_config::BLOG_CONFIG_KEYS.contains(&key)
        && !crate::models::SiteConfig::blog_role_may_write(key))
    .then(|| "this setting is not one a blog holds; it is the network's".to_string())
}

/// The plugin a `plugin.<plugin>.<key>` variable belongs to, `None` for any
/// other key.
fn plugin_of_variable(key: &str) -> Option<&str> {
    let (plugin, rest) = key.strip_prefix("plugin.")?.split_once('.')?;
    (!plugin.is_empty() && !rest.is_empty()).then_some(plugin)
}

/// The plugins `blog` runs: enabled on the network (`plugin_status`) and
/// running on the blog under its blog policy
/// ([`crate::plugin::blog_plugins::active_on`]), read from the database now
/// rather than from what a server last loaded, since a command line process
/// has loaded nothing.
pub async fn plugins_run_by(pool: &PgPool, blog: Uuid) -> Result<HashSet<String>> {
    let enabled = crate::plugin::status::get_enabled_names(pool)
        .await
        .context("failed to read the enabled plugins")?;
    crate::plugin::blog_plugins::reload(pool)
        .await
        .context("failed to read which plugins each blog runs")?;
    Ok(enabled
        .into_iter()
        .filter(|plugin| crate::plugin::blog_plugins::active_on(blog, plugin))
        .collect())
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

    /// A blog holds its name, slogan, front page, theme keys and the
    /// variables of the plugins it runs; every other key is the network's.
    #[test]
    fn a_blog_holds_its_own_settings_and_its_plugins_variables_only() {
        let runs: HashSet<String> = ["trovato_field_access_ref".to_string()].into();
        for key in [
            "site_name",
            "site_slogan",
            "site_front_page",
            crate::theme::registry::DEFAULT_THEME_KEY,
            "plugin.trovato_field_access_ref.field_rules",
        ] {
            assert_eq!(variable_not_per_blog(key, &runs), None, "{key}");
        }
        for key in [
            "site_mail",
            "allow_user_registration",
            "user_registration",
            "cron_interval_secs",
            "ai_switch",
            "plugin.",
            "plugin.trovato_field_access_ref",
            "plugin.trovato_field_access_ref.",
        ] {
            assert!(variable_not_per_blog(key, &runs).is_some(), "{key}");
        }
        // A secret of a plugin the blog runs is still the network's.
        let runs_captcha: HashSet<String> = ["trovato_captcha".to_string()].into();
        for key in super::super::SECRET_VARIABLE_KEYS {
            let runs_it: HashSet<String> = plugin_of_variable(key)
                .map(|p| [p.to_string()].into())
                .unwrap_or_default();
            assert!(variable_not_per_blog(key, &runs_it).is_some(), "{key}");
        }
        assert!(
            variable_not_per_blog("plugin.trovato_captcha.turnstile_secret_key", &runs_captcha)
                .is_some_and(|reason| reason.contains("secret"))
        );
        let Some(reason) = variable_not_per_blog("plugin.trovato_seo.settings", &runs) else {
            panic!("a plugin the blog does not run is the network's");
        };
        assert!(reason.contains("trovato_seo"), "{reason}");
    }

    /// The import rule is not a write right: a blog role still may not
    /// write the name, slogan or front page from a screen.
    #[test]
    fn the_blog_config_keys_are_not_blog_role_write_rights() {
        for key in crate::models::site_config::BLOG_CONFIG_KEYS {
            assert!(
                !crate::models::SiteConfig::blog_role_may_write(key),
                "{key}"
            );
        }
    }
}
