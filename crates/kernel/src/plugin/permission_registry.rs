//! Registry of the permissions plugins declare from `tap_perm`.
//!
//! Built at boot from the tap's JSON output, exactly like
//! [`crate::menu::MenuRegistry`] and [`crate::assistant::AssistantRegistry`],
//! and for a reason those two share: a declaration is a constant, so it is
//! collected once rather than queried during a request.
//!
//! # Why this one is also written to the database
//!
//! The other two registries live only in memory, because only the running
//! server consults them. A permission has a second consumer that is not the
//! running server: `config import` validates a `role.*.yml` file's `permissions`
//! list, and it runs in its own process with a `PgPool` and no `AppState`. A
//! registry it cannot read is a registry that cannot make a plugin's permission
//! nameable in a config file, which is most of the point.
//!
//! So the boot dispatch writes what it found to `plugin_permission`, and both
//! the grid and the import read it back from there. The table is a cache of
//! declarations, never a grant: `role_permissions` remains the only place a
//! permission is actually held by anyone.
//!
//! # A permission belongs to the plugin that declared it first
//!
//! A role holds a permission by its name alone, so whoever a name belongs to
//! has every grant made of it. The row in `plugin_permission` says whose it is
//! (B366), and [`settle`] is the one place that decides:
//!
//! - A permission of the kernel's is no plugin's: its own list, the ones it
//!   makes for content types and their fields, text formats, vote kinds and
//!   workflows. A plugin may describe the ones of a content type it added.
//! - A permission of a plugin that ships with Trovato is that plugin's from
//!   the start ([`super::shipped_permissions`]). Another plugin that had it
//!   before the list existed keeps it until the shipped one declares it.
//! - Any other goes to the first plugin that declares it, and stays its own
//!   when that plugin is disabled, fails, is gone from the disk, or no longer
//!   declares it while a role still holds it.
//! - [`take_from_roles`], which an uninstall calls, takes the plugin's
//!   permissions from every role and frees the names.
//!
//! Anyone else that declares it is refused that permission, keeps the rest,
//! and is named with the reason in the log and at `/admin/plugins`.

use std::collections::{HashMap, HashSet};

use anyhow::{Context, Result};
use sqlx::{PgConnection, PgPool};
use tracing::{info, warn};
use trovato_sdk::types::PermissionDefinition;
use uuid::Uuid;

use super::{names, shipped_permissions};
use crate::content::type_permissions;

/// Longest permission name that fits the column.
const MAX_NAME_LEN: usize = 255;

/// A permission a plugin declared, with the plugin that declared it.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct PluginPermission {
    /// The permission string a role holds and a route checks.
    pub name: String,
    /// The plugin that declared it.
    pub plugin: String,
    /// Human-readable description, shown in the grid.
    pub description: String,
}

/// Why one declaration was dropped.
#[derive(Debug, Clone)]
pub struct PermissionRejection {
    pub plugin: String,
    pub name: String,
    pub reason: String,
}

/// Every permission declared by the plugins that answered `tap_perm`.
#[derive(Debug, Default)]
pub struct PluginPermissionRegistry {
    permissions: Vec<PluginPermission>,
    rejections: Vec<PermissionRejection>,
    /// Every usable declaration, in the order the plugins answered: two
    /// plugins may be here with one name, for [`settle`] to decide between.
    claims: Vec<PluginPermission>,
    /// How many of `rejections` are for what a declaration says rather than
    /// for whose it is; they come first.
    unusable: usize,
    /// The plugins that said what they declare, if only that it is nothing.
    answered: HashSet<String>,
}

impl PluginPermissionRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// Parse the dispatch results, dropping what cannot be stored.
    ///
    /// A rejection is never fatal: one plugin's malformed declaration must not
    /// stop a site booting, so it is recorded and skipped. Of two plugins that
    /// declare one name the earlier has it here; [`settle`] decides again with
    /// what the site has stored.
    pub fn from_tap_results(results: Vec<(String, String)>) -> Self {
        let mut registry = Self::new();

        for (plugin, json) in results {
            // `#[plugin_tap]` serializes the return value, so an array arrives
            // as a JSON array — but a String-returning tap arrives as a JSON
            // string wrapping one, the same double encoding the view and api
            // paths already accept (G-VIEW-OUTPUT-JSON-ENCODED).
            let parsed = serde_json::from_str::<serde_json::Value>(&json)
                .map(|value| match value {
                    serde_json::Value::String(ref inner) => {
                        serde_json::from_str::<serde_json::Value>(inner).unwrap_or(value)
                    }
                    other => other,
                })
                .and_then(serde_json::from_value::<Vec<PermissionDefinition>>);

            let definitions = match parsed {
                Ok(definitions) => definitions,
                Err(e) => {
                    registry.reject(&plugin, "<unparsed>", format!("output did not parse: {e}"));
                    continue;
                }
            };

            registry.answered.insert(plugin.clone());
            let mut seen: HashSet<String> = HashSet::new();

            for definition in definitions {
                let name = definition.name.trim().to_string();
                if name.is_empty() {
                    registry.reject(&plugin, "<unnamed>", "permission name is empty".to_string());
                    continue;
                }
                if name.len() > MAX_NAME_LEN {
                    registry.reject(
                        &plugin,
                        &name,
                        format!("permission name is longer than {MAX_NAME_LEN} bytes"),
                    );
                    continue;
                }
                // It is shown to an administrator and written to the log.
                if name.chars().any(char::is_control) {
                    registry.reject(
                        &plugin,
                        &name,
                        "permission name holds a control character".to_string(),
                    );
                    continue;
                }
                if !seen.insert(name.clone()) {
                    registry.reject(
                        &plugin,
                        &name,
                        "the plugin declares this permission twice".to_string(),
                    );
                    continue;
                }
                // The kernel's own names win. A plugin redeclaring one would
                // otherwise relabel a kernel permission in the grid and imply
                // the plugin owns it. A shipped plugin that repeats one says
                // nothing new and loses nothing, so that is not a refusal.
                if crate::models::role::KERNEL_PERMISSIONS.contains(&name.as_str()) {
                    if !names::is_bundled_only(&plugin) {
                        registry.reject(
                            &plugin,
                            &name,
                            "the kernel already defines this permission".to_string(),
                        );
                    }
                    continue;
                }
                // `use <workflow> transition <transition>` is the shape the
                // moderation workflows derive their permissions in; a plugin
                // declaring one would be granted by, and grant, a transition.
                if is_workflow_permission(&name) {
                    registry.reject(
                        &plugin,
                        &name,
                        "names of the form `use <workflow> transition <transition>` are \
                         reserved for moderation workflows"
                            .to_string(),
                    );
                    continue;
                }

                registry.claims.push(PluginPermission {
                    name,
                    plugin: plugin.clone(),
                    description: definition.description,
                });
            }
        }

        registry.unusable = registry.rejections.len();
        let mut owners: HashMap<String, String> = HashMap::new();
        for claim in registry.claims.clone() {
            if let Some(owner) = owners.get(&claim.name) {
                registry.reject(&claim.plugin, &claim.name, belongs_to(owner));
            } else {
                owners.insert(claim.name.clone(), claim.plugin.clone());
                registry.permissions.push(claim);
            }
        }

        registry
    }

    /// Add plugins that are loaded and have no `tap_perm`: they declare
    /// nothing, which is an answer. One whose tap failed is not among them.
    pub fn with_silent(mut self, plugins: impl IntoIterator<Item = String>) -> Self {
        self.answered.extend(plugins);
        self
    }

    /// Write every rejection to the log.
    pub fn log_rejections(&self) {
        for (at, rejection) in self.rejections.iter().enumerate() {
            let said = if at < self.unusable {
                "dropping an invalid plugin permission declaration"
            } else {
                "a plugin was refused a permission that is not its own"
            };
            warn!(
                plugin = %rejection.plugin,
                permission = ?rejection.name,
                reason = %rejection.reason,
                "{said}"
            );
        }
    }

    fn reject(&mut self, plugin: &str, name: &str, reason: String) {
        self.rejections.push(PermissionRejection {
            plugin: plugin.to_string(),
            name: name.to_string(),
            reason,
        });
    }

    pub fn permissions(&self) -> &[PluginPermission] {
        &self.permissions
    }

    pub fn rejections(&self) -> &[PermissionRejection] {
        &self.rejections
    }

    pub fn is_empty(&self) -> bool {
        self.permissions.is_empty()
    }

    pub fn len(&self) -> usize {
        self.permissions.len()
    }
}

/// Whether `name` has the shape the kernel makes a workflow transition's
/// permission in.
fn is_workflow_permission(name: &str) -> bool {
    name.starts_with("use ") && name.contains(" transition ")
}

/// Whether `name` is a permission of the kernel's whatever the site holds.
fn is_kernels(name: &str) -> bool {
    crate::models::role::KERNEL_PERMISSIONS.contains(&name) || is_workflow_permission(name)
}

/// Why a plugin does not get a permission of `owner`'s.
fn belongs_to(owner: &str) -> String {
    format!(
        "it belongs to {owner}, which declared it first. Give this permission another name. If \
         {owner} is no longer used, uninstall it (trovato plugin uninstall {owner}): that takes \
         the permission from every role and frees the name"
    )
}

/// Why a plugin does not get a permission of the shipped plugin `owner`'s.
fn belongs_to_shipped(owner: &str) -> String {
    format!(
        "it belongs to {owner}, a plugin that ships with Trovato, whether or not that plugin is \
         enabled. Give this permission another name"
    )
}

/// The permissions the kernel makes for what the site holds now.
#[derive(Debug, Default)]
pub struct MadeByKernel {
    /// Each name, with the plugin that added the content type it is for;
    /// `None` for one of a text format or a vote kind.
    names: HashMap<String, Option<String>>,
    /// What a permission of a field starts with, by content type.
    fields: Vec<(String, Option<String>)>,
}

impl MadeByKernel {
    /// What the network's content types, text formats and vote kinds make. A
    /// site's own types are left out: a member of one site adds them, and that
    /// must not decide what a plugin of the network's may declare.
    ///
    /// Uses the pool, so read it before opening a transaction.
    pub async fn read(pool: &PgPool) -> Result<Self> {
        let mut made = Self::default();
        let formats = crate::content::text_format::list(pool)
            .await
            .context("failed to read the text formats")?;
        let kinds = crate::votes::kinds::list(pool)
            .await
            .context("failed to read the vote kinds")?;
        made.names.extend(
            formats
                .iter()
                .filter_map(|f| f.permission())
                .chain(
                    kinds
                        .iter()
                        .flat_map(|k| [k.vote_permission(), k.results_permission()]),
                )
                .map(|name| (name, None)),
        );
        let types: Vec<(String, String)> =
            sqlx::query_as("SELECT type, plugin FROM item_type WHERE kind = $1")
                .bind(crate::content::kind::CONTENT_KIND)
                .fetch_all(pool)
                .await
                .context("failed to read the content types")?;
        for (item_type, plugin) in types {
            for name in type_permissions::names_for_type(&item_type) {
                made.names.entry(name).or_insert(Some(plugin.clone()));
            }
            for operation in ["view", "edit"] {
                made.fields.push((
                    crate::content::field_limits::permission(operation, &item_type, ""),
                    Some(plugin.clone()),
                ));
            }
        }
        Ok(made)
    }

    /// Whose content type `name` is a permission for (`Some(None)`: not a
    /// content type's), or `None` when the kernel does not make it.
    fn made(&self, name: &str) -> Option<Option<&str>> {
        self.names
            .get(name)
            .or_else(|| {
                self.fields
                    .iter()
                    .find(|(prefix, _)| name.starts_with(prefix))
                    .map(|(_, plugin)| plugin)
            })
            .map(Option::as_deref)
    }
}

/// Whose each declared permission is, given the plugin each stored one belongs
/// to: the accepted claims in their own order, and the refusals.
fn decide(
    claims: &[PluginPermission],
    stored: &HashMap<String, String>,
    kernel: &MadeByKernel,
    shipped: impl Fn(&str) -> Option<&'static str>,
) -> (Vec<PluginPermission>, Vec<PermissionRejection>) {
    let mut owners: HashMap<&str, &str> = HashMap::new();
    // A shipped plugin's own first: nobody else's claim comes before them.
    for claim in claims {
        if shipped(&claim.name) == Some(claim.plugin.as_str()) {
            owners.insert(&claim.name, &claim.plugin);
        }
    }
    let mut accepted = Vec::new();
    let mut refused = Vec::new();
    for claim in claims {
        let (name, plugin) = (claim.name.as_str(), claim.plugin.as_str());
        let had = stored.get(name).map(String::as_str);
        let refusal = if let Some(owner) = owners.get(name) {
            (*owner != plugin).then(|| match shipped(name) {
                Some(shipper) if shipper == *owner => belongs_to_shipped(owner),
                _ => belongs_to(owner),
            })
        } else if let Some(shipper) = shipped(name)
            // A site's own plugin that had it before the list existed keeps
            // it; one that shipped with it has given it away.
            && (had != Some(plugin) || names::is_bundled_only(plugin))
        {
            Some(belongs_to_shipped(shipper))
        } else if let Some(owner) = had {
            (owner != plugin).then(|| belongs_to(owner))
        } else if let Some(of_type) = kernel.made(name)
            && of_type != Some(plugin)
            // One that ships with Trovato describes its own type's, whoever
            // added the type to this site first.
            && !names::is_bundled_only(plugin)
        {
            Some(
                "the kernel already defines this permission, for a content type, field, text \
                 format or vote kind of this site"
                    .to_string(),
            )
        } else {
            None
        };
        match refusal {
            Some(reason) => refused.push(PermissionRejection {
                plugin: claim.plugin.clone(),
                name: claim.name.clone(),
                reason,
            }),
            None => {
                owners.insert(name, plugin);
                accepted.push(claim.clone());
            }
        }
    }
    (accepted, refused)
}

/// Every write of `plugin_permission` holds this lock until it commits, so two
/// servers that start at once, or an uninstall beside a start, decide one
/// after the other.
async fn lock(conn: &mut PgConnection) -> Result<()> {
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('trovato.plugin_permission', 0))")
        .execute(conn)
        .await
        .context("failed to take the plugin permission lock")?;
    Ok(())
}

/// [`settle`], stored.
pub async fn persist(
    pool: &PgPool,
    registry: &PluginPermissionRegistry,
) -> Result<PluginPermissionRegistry> {
    settle(pool, registry, true).await
}

/// Decide whose each declared permission is, as the module's own words say,
/// and with `store` write it. Returns what each plugin has, and every refusal.
///
/// A plugin that did not answer (disabled, or its tap failed) keeps what it
/// has. One that answered and no longer declares a permission keeps it while a
/// role holds it: the grants were made to that plugin.
pub async fn settle(
    pool: &PgPool,
    registry: &PluginPermissionRegistry,
    store: bool,
) -> Result<PluginPermissionRegistry> {
    // Read first: these use the pool, and the transaction holds a connection.
    let kernel = MadeByKernel::read(pool).await?;
    let mut tx = pool.begin().await.context("begin permission refresh")?;
    if store {
        lock(&mut tx).await?;
    }
    let rows: Vec<(String, String, String, bool)> = sqlx::query_as(
        "SELECT p.name, p.plugin, p.description, \
                EXISTS (SELECT 1 FROM role_permissions r WHERE r.permission = p.name) \
         FROM plugin_permission p",
    )
    .fetch_all(&mut *tx)
    .await
    .context("failed to read the stored plugin permissions")?;

    let claimed: HashSet<(&str, &str)> = registry
        .claims
        .iter()
        .map(|c| (c.plugin.as_str(), c.name.as_str()))
        .collect();
    let mut stored: HashMap<String, String> = HashMap::new();
    let mut described: HashMap<String, String> = HashMap::new();
    let mut gone: Vec<String> = Vec::new();
    for (name, plugin, description, held) in rows {
        let dropped = registry.answered.contains(&plugin)
            && !claimed.contains(&(plugin.as_str(), name.as_str()));
        if is_kernels(&name) || (dropped && !held) {
            gone.push(name);
        } else {
            described.insert(name.clone(), description);
            stored.insert(name, plugin);
        }
    }

    let (accepted, refused) = decide(
        &registry.claims,
        &stored,
        &kernel,
        shipped_permissions::owner,
    );
    if store {
        // Before the new owners' rows, which may take a freed name.
        if !gone.is_empty() {
            sqlx::query("DELETE FROM plugin_permission WHERE name = ANY($1)")
                .bind(&gone)
                .execute(&mut *tx)
                .await
                .context("clear the permissions no plugin declares")?;
        }
        for permission in &accepted {
            let before = stored.get(&permission.name);
            if before == Some(&permission.plugin)
                && described.get(&permission.name) == Some(&permission.description)
            {
                continue;
            }
            if let Some(before) = before.filter(|before| **before != permission.plugin) {
                info!(
                    permission = ?permission.name,
                    from = %before,
                    to = %permission.plugin,
                    "a permission went to the shipped plugin it belongs to"
                );
            }
            sqlx::query(
                "INSERT INTO plugin_permission (name, plugin, description)
                 VALUES ($1, $2, $3)
                 ON CONFLICT (name) DO UPDATE
                    SET plugin = EXCLUDED.plugin, description = EXCLUDED.description",
            )
            .bind(&permission.name)
            .bind(&permission.plugin)
            .bind(&permission.description)
            .execute(&mut *tx)
            .await
            .context("store a declared permission")?;
        }
    }
    tx.commit().await.context("commit permission refresh")?;

    let mut rejections = registry.rejections[..registry.unusable].to_vec();
    rejections.extend(refused);
    Ok(PluginPermissionRegistry {
        permissions: accepted,
        rejections,
        claims: registry.claims.clone(),
        unusable: registry.unusable,
        answered: registry.answered.clone(),
    })
}

/// Whether any stored permission belongs to `plugin`.
pub async fn has_any(pool: &PgPool, plugin: &str) -> Result<bool> {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM plugin_permission WHERE plugin = $1)")
        .bind(plugin)
        .fetch_one(pool)
        .await
        .context("failed to look for the plugin's permissions")
}

/// What an uninstall does with a plugin's permissions: take each from every
/// role that holds it, a site's own roles included, with the event that
/// records it, and free its name, all on the uninstall's transaction `conn`.
///
/// A permission the kernel also gives meaning (its own, or one of a content
/// type that is still there, on the network or on a site) stays with the
/// roles: they hold it for the content. `kernel` says which those are. Returns
/// what each role lost.
pub async fn take_from_roles(
    conn: &mut PgConnection,
    kernel: &MadeByKernel,
    audit: &crate::services::audit::AuditTrail,
    plugin: &str,
) -> Result<Vec<crate::services::role::RevokedGrants>> {
    lock(conn).await?;
    let owned: Vec<String> =
        sqlx::query_scalar("DELETE FROM plugin_permission WHERE plugin = $1 RETURNING name")
            .bind(plugin)
            .fetch_all(&mut *conn)
            .await
            .context("failed to free the plugin's permissions")?;
    let names: Vec<String> = owned
        .into_iter()
        .filter(|name| !is_kernels(name) && kernel.made(name).is_none())
        .collect();
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let mut kept: Vec<(Uuid, String)> = Vec::new();
    let site_types: Vec<(Uuid, String)> =
        sqlx::query_as("SELECT tenant_id, type FROM site_item_type")
            .fetch_all(&mut *conn)
            .await
            .context("failed to read the sites' content types")?;
    for (site, item_type) in site_types {
        let of_type = type_permissions::names_for_type(&item_type);
        let fields =
            ["view", "edit"].map(|op| crate::content::field_limits::permission(op, &item_type, ""));
        kept.extend(
            names
                .iter()
                .filter(|n| of_type.contains(n) || fields.iter().any(|f| n.starts_with(f)))
                .map(|n| (site, n.clone())),
        );
    }
    crate::services::role::revoke_everywhere_in(audit, conn, &names, &kept).await
}

/// Every permission any plugin has declared, ordered by plugin then name.
///
/// The grid renders these beside the kernel's own, and `config import`
/// validates against them. Both need the same list, so it lives here.
pub async fn load_all(pool: &PgPool) -> Result<Vec<PluginPermission>> {
    let rows = sqlx::query_as::<_, (String, String, String)>(
        "SELECT name, plugin, description FROM plugin_permission ORDER BY plugin, name",
    )
    .fetch_all(pool)
    .await
    .context("failed to list declared plugin permissions")?;

    Ok(rows
        .into_iter()
        .map(|(name, plugin, description)| PluginPermission {
            name,
            plugin,
            description,
        })
        .collect())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn claim(plugin: &str, name: &str) -> PluginPermission {
        PluginPermission {
            name: name.to_string(),
            plugin: plugin.to_string(),
            description: String::new(),
        }
    }

    fn shipped(name: &str) -> Option<&'static str> {
        (name == "do shipped things").then_some("trovato_new")
    }

    /// Who gets `do shipped things`, and who is refused it.
    fn decided(stored: Option<&str>, claims: &[&str]) -> (Vec<String>, Vec<String>) {
        let name = "do shipped things";
        let stored = stored
            .map(|owner| (name.to_string(), owner.to_string()))
            .into_iter()
            .collect();
        let claims: Vec<_> = claims.iter().map(|plugin| claim(plugin, name)).collect();
        let (accepted, refused) = decide(&claims, &stored, &MadeByKernel::default(), shipped);
        (
            accepted.into_iter().map(|p| p.plugin).collect(),
            refused.into_iter().map(|p| p.plugin).collect(),
        )
    }

    fn list(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| (*n).to_string()).collect()
    }

    /// Moving a line of the shipped list moves the permission, whatever the
    /// old plugin still declares and whichever answers first.
    #[test]
    fn a_shipped_permission_moves_with_the_list() {
        for claims in [
            ["trovato_old", "trovato_new"],
            ["trovato_new", "trovato_old"],
        ] {
            assert_eq!(
                decided(Some("trovato_old"), &claims),
                (list(&["trovato_new"]), list(&["trovato_old"]))
            );
        }
        // Not to a plugin that is not there to take it, nor back.
        assert_eq!(
            decided(Some("trovato_old"), &["trovato_old"]),
            (list(&[]), list(&["trovato_old"]))
        );
    }

    /// A site's own plugin that had a name before Trovato shipped it keeps it
    /// until the shipped plugin declares it; no other gets it meanwhile.
    #[test]
    fn a_sites_plugin_keeps_a_name_until_the_shipped_one_declares_it() {
        assert_eq!(
            decided(Some("ledger"), &["a_taker", "ledger"]),
            (list(&["ledger"]), list(&["a_taker"]))
        );
        assert_eq!(
            decided(Some("ledger"), &["ledger", "trovato_new"]),
            (list(&["trovato_new"]), list(&["ledger"]))
        );
    }

    /// What cannot be a permission's name is refused for that, and a shipped
    /// plugin repeating a kernel permission is not refused anything.
    #[test]
    fn what_a_declaration_says_is_checked_first() {
        let long = "x".repeat(MAX_NAME_LEN + 1);
        let names = ["", &long, "two\nlines", "good", "good", "administer users"];
        let json = |names: &[&str]| {
            let list: Vec<_> = names
                .iter()
                .map(|n| serde_json::json!({ "name": n, "description": "" }))
                .collect();
            serde_json::to_string(&list).unwrap()
        };
        let registry = PluginPermissionRegistry::from_tap_results(vec![
            ("ledger".to_string(), json(&names)),
            ("trovato_new".to_string(), json(&["administer users"])),
        ]);
        assert_eq!(registry.permissions(), [claim("ledger", "good")]);
        let reasons: Vec<&str> = registry
            .rejections()
            .iter()
            .map(|r| r.reason.as_str())
            .collect();
        assert_eq!(reasons.len(), 5, "{reasons:?}");
        for (reason, says) in reasons.iter().zip([
            "is empty",
            "longer than",
            "control character",
            "twice",
            "the kernel already defines",
        ]) {
            assert!(reason.contains(says), "{reason}");
        }
    }
}
