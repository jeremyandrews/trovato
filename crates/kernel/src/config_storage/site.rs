//! A config set imported into, or exported from, one site (hosted tenancy,
//! BG43a, `docs/design/hosted-tenancy.md`): which config entity types a site
//! holds, and which site holds each stored id.
//!
//! `trovato config import|export --site` runs in the site's
//! [`crate::tenant_scope`]; [`super::yaml`] asks [`network_only`] what to
//! skip and [`holders`] whose rows an id names.

use std::collections::HashSet;

use anyhow::{Context, Result};
use sqlx::PgPool;
use uuid::Uuid;

use super::{ConfigEntity, ConfigStorage, entity_types};
use crate::models::tenant::DEFAULT_TENANT_ID;

/// Why a config entity type is the network's alone, `None` for a type a
/// site holds its own rows of. Every type in
/// [`super::yaml::ENTITY_TYPE_ORDER`] is decided here; a plugin table is the
/// network's when it has no `tenant_id` ([`plugin_table_is_per_site`]).
pub fn network_only(entity_type: &str) -> Option<&'static str> {
    match entity_type {
        entity_types::PLUGIN_STATUS => Some(
            "plugins are enabled for a site with `trovato site plugin enable`, never by its config",
        ),
        entity_types::ROLE => Some(
            "config roles are the network's; a site's own roles are made with `trovato site role`",
        ),
        entity_types::LANGUAGE => Some("languages are the network's"),
        entity_types::VOTE_KIND => Some("vote kinds are the network's"),
        _ => None,
    }
}

/// The scope `trovato config import|export --site <machine_name>` runs in:
/// the site's own. A name no site has, and the network's own site (whose
/// config the commands without `--site` handle), are refused naming it.
pub async fn scope(pool: &PgPool, machine_name: &str) -> Result<crate::tenant_scope::Scope> {
    let scope = crate::tenant_scope::of_site(pool, machine_name).await?;
    if scope.network_host {
        anyhow::bail!(
            "'{machine_name}' is the main site, not a hosted site: run the command without --site"
        );
    }
    Ok(scope)
}

/// Why a variable is not a site's to hold, `None` for one it may (BG52a):
///
/// - the keys of [`crate::models::site_config::SITE_CONFIG_KEYS`], its name,
///   slogan, email address and front page among them;
/// - the keys a site role may write
///   ([`crate::models::SiteConfig::site_role_may_write`]), its theme choice
///   and theme settings;
/// - `plugin.<plugin>.<key>` of a plugin in `runs`, the plugins the site
///   runs ([`plugins_run_by`]); a variable of any other plugin is refused
///   naming the plugin.
///
/// Every other key is the network's, and so is every secret
/// (`is_secret`: a [`super::SECRET_VARIABLE_KEYS`] entry or a declared `secret` setting), even of a plugin the site runs: a
/// config set carries a secret only as an `env:` reference, which is never
/// resolved for a site, and the import's secret check reads the network's
/// row, so a site's secret could neither be loaded nor round trip.
pub fn variable_not_per_site(key: &str, runs: &HashSet<String>, is_secret: bool) -> Option<String> {
    if is_secret {
        return Some(
            "a secret stays the network's: a config set carries it only as an `env:` \
             reference, which is never resolved for a site"
                .to_string(),
        );
    }
    if let Some(plugin) = plugin_of_variable(key) {
        return (!runs.contains(plugin)).then(|| {
            format!(
                "the site does not run plugin '{plugin}', so its settings stay the network's \
                 (enable it on the site with `trovato site plugin enable` first)"
            )
        });
    }
    (!crate::models::site_config::SITE_CONFIG_KEYS.contains(&key)
        && !crate::models::SiteConfig::site_role_may_write(key))
    .then(|| "this setting is not one a site holds; it is the network's".to_string())
}

/// The plugin a `plugin.<plugin>.<key>` variable belongs to, `None` for any
/// other key.
fn plugin_of_variable(key: &str) -> Option<&str> {
    let (plugin, rest) = key.strip_prefix("plugin.")?.split_once('.')?;
    (!plugin.is_empty() && !rest.is_empty()).then_some(plugin)
}

/// The plugins `site` runs: enabled on the network (`plugin_status`) and
/// running on the site under its site policy
/// ([`crate::plugin::site_plugins::active_on`]), read from the database now
/// rather than from what a server last loaded, since a command line process
/// has loaded nothing.
pub async fn plugins_run_by(pool: &PgPool, site: Uuid) -> Result<HashSet<String>> {
    let enabled = crate::plugin::status::get_enabled_names(pool)
        .await
        .context("failed to read the enabled plugins")?;
    crate::plugin::site_plugins::reload(pool)
        .await
        .context("failed to read which plugins each site runs")?;
    Ok(enabled
        .into_iter()
        .filter(|plugin| crate::plugin::site_plugins::active_on(site, plugin))
        .collect())
}

/// Whether a plugin's config table names its site in `tenant_id`.
pub async fn plugin_table_is_per_site(pool: &PgPool, table: &str) -> Result<bool> {
    Ok(super::plugin_config::table_shape(pool, table)
        .await?
        .is_some_and(|shape| shape.columns.iter().any(|c| c == "tenant_id")))
}

/// For a per site type, the statement listing every stored row of the keys
/// in `$1` with the site holding it (`NULL` for the network's), and whether
/// the type is keyed per site, so that another site's row of the same key is
/// a row of its own rather than this one.
fn holders_sql(entity_type: &str) -> Option<(&'static str, bool)> {
    let sql = match entity_type {
        entity_types::ITEM_TYPE => {
            return Some((
                // Nobody holds a type's name for a site: it writes its own copy.
                "SELECT type, tenant_id FROM site_item_type WHERE type = ANY($1)",
                true,
            ));
        }
        entity_types::TEXT_FORMAT => {
            return Some((
                "SELECT format, tenant_id FROM site_text_format WHERE format = ANY($1) \
                 UNION ALL SELECT format, NULL FROM text_format WHERE format = ANY($1)",
                true,
            ));
        }
        entity_types::CATEGORY => {
            return Some((
                "SELECT id, tenant_id FROM category WHERE id = ANY($1)",
                true,
            ));
        }
        // Nor a lens's, or a weight's: what is shipped is read until the site
        // writes its own.
        entity_types::LENS => {
            return Some((
                "SELECT item_type || '.' || lens, tenant_id FROM site_lens_config \
                 WHERE item_type || '.' || lens = ANY($1)",
                true,
            ));
        }
        // A shipped weight that a site's own set leaves out is that site's to
        // have taken away.
        entity_types::SEARCH_FIELD_CONFIG => {
            return Some((
                "SELECT id::text, tenant_id FROM site_search_field_config \
                 WHERE id::text = ANY($1) AND field_name <> '' \
                 UNION ALL \
                 SELECT c.id::text, o.tenant_id FROM search_field_config c \
                 JOIN site_search_field_config o ON o.item_type = c.bundle AND o.field_name = '' \
                 WHERE c.id::text = ANY($1) AND NOT c.superseded \
                   AND NOT EXISTS (SELECT 1 FROM site_search_field_config f \
                                   WHERE f.tenant_id = o.tenant_id AND f.item_type = c.bundle \
                                     AND f.field_name = c.field_name)",
                true,
            ));
        }
        entity_types::TAG => {
            "SELECT id::text, tenant_id FROM category_tag_rows WHERE id::text = ANY($1)"
        }
        // Live names the main site, which changes it; every site has it.
        entity_types::STAGE => {
            "SELECT t.id::text, t.tenant_id FROM category_tag t \
             JOIN stage_config c ON c.tag_id = t.id WHERE t.id::text = ANY($1)"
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
        entity_types::TILE => {
            "SELECT id::text, tenant_id FROM tile_placement WHERE id::text = ANY($1)"
        }
        entity_types::MENU => {
            return Some((
                "SELECT name::text, tenant_id FROM menu WHERE name = ANY($1)",
                true,
            ));
        }
        entity_types::MENU_LINK => {
            "SELECT id::text, tenant_id FROM item WHERE id::text = ANY($1) AND kind = 7"
        }
        _ => return None,
    };
    Some((sql, false))
}

/// Which of `keys` of `entity_type` are stored on `site`, and which are held
/// by another site or the network, so that no import into `site` writes
/// them. A type with no such rows (a variable, keyed by site) holds neither.
pub async fn holders(
    storage: &dyn ConfigStorage,
    pool: &PgPool,
    entity_type: &str,
    site: Uuid,
    keys: &[String],
) -> Result<Holders> {
    let rows: Vec<(String, Option<Uuid>)> = if let Some((sql, keyed_per_site)) =
        holders_sql(entity_type)
    {
        let rows: Vec<(String, Option<Uuid>)> = sqlx::query_as(sql)
            .bind(keys)
            .fetch_all(pool)
            .await
            .with_context(|| format!("failed to read which sites hold these {entity_type} rows"))?;
        rows.into_iter()
            .filter(|(_, holder)| !keyed_per_site || holder.is_none_or(|h| h == site))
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
            Some(holder) if holder == site => holders.own.insert(key),
            Some(holder) if holder != DEFAULT_TENANT_ID => holders.other_site.insert(key),
            _ => holders.network.insert(key),
        };
    }
    Ok(holders)
}

/// What [`holders`] found.
#[derive(Debug, Default)]
pub struct Holders {
    /// Keys stored on the site.
    pub own: HashSet<String>,
    /// Keys stored on the network, which every site sees.
    pub network: HashSet<String>,
    /// Keys stored on another site.
    pub other_site: HashSet<String>,
}

/// The machine names, of `names`, that a tile of another site or the network
/// holds and none of this site's does: a new tile may not take one. A theme
/// places a tile of the same name on every site using it, so the site's own
/// tile of that name can always be imported again. The tiles every site is made
/// with hold their names from nobody (`services::standard_menus`).
pub async fn tile_names_held_elsewhere(
    pool: &PgPool,
    site: Uuid,
    names: &[String],
) -> Result<HashSet<String>> {
    let held: Vec<String> = sqlx::query_scalar(
        "SELECT p.machine_name FROM tile_placement p \
         WHERE p.machine_name = ANY($1) AND p.tenant_id <> $2 AND p.machine_name <> ALL($3) \
         AND NOT EXISTS (SELECT 1 FROM tile_placement own \
                         WHERE own.machine_name = p.machine_name AND own.tenant_id = $2)",
    )
    .bind(names)
    .bind(site)
    .bind(
        crate::services::standard_menus::ALL
            .iter()
            .map(|menu| menu.tile)
            .collect::<Vec<_>>(),
    )
    .fetch_all(pool)
    .await
    .context("failed to read which sites hold these tile machine names")?;
    Ok(held.into_iter().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every kernel config type has a site policy: the network's alone, a
    /// per site type whose stored rows name their site, or a variable, keyed
    /// by site. A type added without one fails here.
    #[test]
    fn every_config_type_has_a_site_policy() {
        for entity_type in super::super::yaml::ENTITY_TYPE_ORDER {
            assert!(
                network_only(entity_type).is_some()
                    || holders_sql(entity_type).is_some()
                    || *entity_type == entity_types::VARIABLE,
                "{entity_type} has no site policy in config_storage::site"
            );
        }
    }

    /// A site holds its name, slogan, email address, front page, theme keys and the
    /// variables of the plugins it runs; every other key is the network's.
    #[test]
    fn a_site_holds_its_own_settings_and_its_plugins_variables_only() {
        let runs: HashSet<String> = ["trovato_field_access_ref".to_string()].into();
        for key in [
            "site_name",
            "site_slogan",
            "site_mail",
            "site_front_page",
            crate::theme::registry::DEFAULT_THEME_KEY,
            "plugin.trovato_field_access_ref.field_rules",
        ] {
            assert_eq!(variable_not_per_site(key, &runs, false), None, "{key}");
        }
        for key in [
            "allow_user_registration",
            "user_registration",
            "cron_interval_secs",
            "ai_switch",
            "plugin.",
            "plugin.trovato_field_access_ref",
            "plugin.trovato_field_access_ref.",
        ] {
            assert!(variable_not_per_site(key, &runs, false).is_some(), "{key}");
        }
        // A secret of a plugin the site runs is still the network's.
        let runs_captcha: HashSet<String> = ["trovato_captcha".to_string()].into();
        for key in super::super::SECRET_VARIABLE_KEYS {
            let runs_it: HashSet<String> = plugin_of_variable(key)
                .map(|p| [p.to_string()].into())
                .unwrap_or_default();
            assert!(
                variable_not_per_site(key, &runs_it, true).is_some(),
                "{key}"
            );
        }
        assert!(
            variable_not_per_site(
                "plugin.trovato_captcha.turnstile_secret_key",
                &runs_captcha,
                true
            )
            .is_some_and(|reason| reason.contains("secret"))
        );
        let Some(reason) = variable_not_per_site("plugin.trovato_seo.settings", &runs, false)
        else {
            panic!("a plugin the site does not run is the network's");
        };
        assert!(reason.contains("trovato_seo"), "{reason}");
    }

    /// The import rule is not a write right: the theme screens' writers still
    /// may not write the name, slogan, email address or front page.
    #[test]
    fn the_site_config_keys_are_not_site_role_write_rights() {
        for key in crate::models::site_config::SITE_CONFIG_KEYS {
            assert!(
                !crate::models::SiteConfig::site_role_may_write(key),
                "{key}"
            );
        }
    }
}
