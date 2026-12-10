//! Plugins per blog (hosted tenancy part 10, `docs/design/hosted-tenancy.md`,
//! "Plugins per blog").
//!
//! The plugins an install has are the network's catalogue: the operator
//! installs, upgrades and removes their code, and enables or disables each
//! network wide (`plugin_status`), as on a single site. In `host` mode each
//! blog then runs a catalogue plugin or not, decided by the plugin's
//! [`BlogPolicy`] (`plugin_blog_policy`, no row meaning [`BlogPolicy::Required`])
//! and, for [`BlogPolicy::BlogChoice`] and [`BlogPolicy::OperatorAssigned`], the
//! blog's own row in `plugin_tenant`.
//!
//! Every place a plugin can act on a request asks [`active_here`]: tap
//! dispatch ([`crate::tap::TapRegistry`]), the plugin gates and plugin served
//! routes ([`crate::state::AppState::is_plugin_enabled`]), the menu entries a
//! plugin declares, the gathers a plugin seeded, its static files, the
//! `plugin-api` host calls, and the audit trail. The answer comes from a
//! snapshot held in memory, loaded at startup in `host` mode and rebuilt on a
//! [`CacheKind::BlogPlugins`] bump, so a request costs no query. Outside a
//! blog's own host (a single site, the network host, the CLI, a network wide
//! job) every plugin enabled network wide is active, exactly as before.
//!
//! Disabling a plugin on a blog deletes nothing: its rows, variables and cache
//! entries on the blog stay where they are, and enabling it again finds them.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result, bail};
use sqlx::PgPool;
use uuid::Uuid;

use crate::cache::generation::{CacheKind, clear_then_bump};

/// The permission a blog role holds to enable and disable, on its own blog,
/// the catalogue plugins offered to blogs ([`BlogPolicy::BlogChoice`]).
/// Held by every blog's seeded `owner` role.
pub const ADMINISTER_BLOG_PLUGINS: &str = "administer blog plugins";

/// How a catalogue plugin is offered to blogs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BlogPolicy {
    /// Off on a blog until the blog enables it; the blog may disable it again.
    BlogChoice,
    /// On for every blog; no blog can disable it. The default.
    Required,
    /// Never runs on a blog's own host, and is never offered to a blog.
    NetworkOnly,
    /// Runs only on the blogs the operator enabled it for; no blog's own
    /// roles see, enable or disable it, not even on a blog it runs on.
    OperatorAssigned,
}

impl BlogPolicy {
    /// Every policy, in the order the CLI lists them.
    pub const ALL: [BlogPolicy; 4] = [
        BlogPolicy::BlogChoice,
        BlogPolicy::Required,
        BlogPolicy::NetworkOnly,
        BlogPolicy::OperatorAssigned,
    ];

    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            BlogPolicy::BlogChoice => "blog_choice",
            BlogPolicy::Required => "required",
            BlogPolicy::NetworkOnly => "network_only",
            BlogPolicy::OperatorAssigned => "operator_assigned",
        }
    }

    /// The policy a stored name names.
    pub fn parse(name: &str) -> Option<BlogPolicy> {
        Self::ALL.into_iter().find(|policy| policy.as_str() == name)
    }
}

impl std::fmt::Display for BlogPolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// What the stored policies and per blog rows say, held in memory.
#[derive(Debug, Default)]
struct Snapshot {
    /// Each plugin's policy; a plugin missing here is [`BlogPolicy::Required`].
    policies: HashMap<String, BlogPolicy>,
    /// The plugins each blog has enabled (`plugin_tenant.enabled`).
    enabled: HashMap<Uuid, HashSet<String>>,
}

impl Snapshot {
    fn policy(&self, plugin: &str) -> BlogPolicy {
        self.policies
            .get(plugin)
            .copied()
            .unwrap_or(BlogPolicy::Required)
    }

    fn active_on(&self, blog: Uuid, plugin: &str) -> bool {
        match self.policy(plugin) {
            BlogPolicy::Required => true,
            BlogPolicy::NetworkOnly => false,
            BlogPolicy::BlogChoice | BlogPolicy::OperatorAssigned => self
                .enabled
                .get(&blog)
                .is_some_and(|plugins| plugins.contains(plugin)),
        }
    }
}

/// The snapshot every request reads. Empty until [`reload`] runs, which
/// makes every plugin [`BlogPolicy::Required`]: only `host` mode loads it,
/// and only a blog's own host reads it.
static SNAPSHOT: RwLock<Option<Arc<Snapshot>>> = RwLock::new(None);

fn snapshot() -> Arc<Snapshot> {
    SNAPSHOT
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .unwrap_or_default()
}

/// Read the stored policies and per blog rows into memory, replacing what
/// was held. On a failed read the old snapshot stays in use.
pub async fn reload(pool: &PgPool) -> Result<()> {
    let policies: Vec<(String, String)> =
        sqlx::query_as("SELECT plugin, policy FROM plugin_blog_policy")
            .fetch_all(pool)
            .await
            .context("failed to read plugin blog policies")?;
    let rows: Vec<(String, Uuid)> =
        sqlx::query_as("SELECT plugin, tenant_id FROM plugin_tenant WHERE enabled")
            .fetch_all(pool)
            .await
            .context("failed to read per blog plugin enabling")?;
    let mut next = Snapshot::default();
    for (plugin, policy) in policies {
        // The column's CHECK admits only the four names.
        if let Some(policy) = BlogPolicy::parse(&policy) {
            next.policies.insert(plugin, policy);
        }
    }
    for (plugin, tenant) in rows {
        next.enabled.entry(tenant).or_default().insert(plugin);
    }
    *SNAPSHOT
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(next));
    Ok(())
}

/// Replace the snapshot with `policies` and `enabled` (blog, plugin) rows, as
/// a reload from those stored rows would. For unit tests of the readers.
#[cfg(test)]
pub(crate) fn set_for_tests(policies: &[(&str, BlogPolicy)], enabled: &[(Uuid, &str)]) {
    let mut next = Snapshot::default();
    for (plugin, policy) in policies {
        next.policies.insert((*plugin).to_string(), *policy);
    }
    for (blog, plugin) in enabled {
        next.enabled
            .entry(*blog)
            .or_default()
            .insert((*plugin).to_string());
    }
    *SNAPSHOT
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(next));
}

/// Whether `plugin` runs on `blog` (its network wide status aside).
pub fn active_on(blog: Uuid, plugin: &str) -> bool {
    snapshot().active_on(blog, plugin)
}

/// Whether `plugin` runs in the current scope: on a blog's own host (a
/// request there, or a job enqueued from it), as the blog's enabling says;
/// everywhere else, always. A name the catalogue does not hold (`core`, a
/// kernel owner) is [`BlogPolicy::Required`], so it is always active.
pub fn active_here(plugin: &str) -> bool {
    match crate::tenant_scope::blog_host_tenant() {
        None => true,
        Some(blog) => active_on(blog, plugin),
    }
}

/// `plugin`'s policy as held in memory.
pub fn policy_of(plugin: &str) -> BlogPolicy {
    snapshot().policy(plugin)
}

/// One catalogue plugin as a blog's own roles see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offered {
    /// The plugin's name.
    pub plugin: String,
    /// Whether it runs on the blog.
    pub enabled: bool,
    /// Whether the blog may switch it: [`BlogPolicy::BlogChoice`] only; a
    /// [`BlogPolicy::Required`] plugin is listed as on and fixed.
    pub switchable: bool,
}

/// The catalogue plugins `blog`'s own roles see: every plugin in `installed`
/// (the plugins enabled network wide) that is [`BlogPolicy::BlogChoice`] or
/// [`BlogPolicy::Required`], sorted by name. A [`BlogPolicy::NetworkOnly`] or
/// [`BlogPolicy::OperatorAssigned`] plugin is never listed, even on a blog it
/// runs on.
pub fn offered_to(blog: Uuid, installed: &HashSet<String>) -> Vec<Offered> {
    let snapshot = snapshot();
    let mut offered: Vec<Offered> = installed
        .iter()
        .filter_map(|plugin| match snapshot.policy(plugin) {
            BlogPolicy::BlogChoice => Some(Offered {
                plugin: plugin.clone(),
                enabled: snapshot.active_on(blog, plugin),
                switchable: true,
            }),
            BlogPolicy::Required => Some(Offered {
                plugin: plugin.clone(),
                enabled: true,
                switchable: false,
            }),
            BlogPolicy::NetworkOnly | BlogPolicy::OperatorAssigned => None,
        })
        .collect();
    offered.sort_by(|a, b| a.plugin.cmp(&b.plugin));
    offered
}

/// Apply a change on this server at once and tell the others: reload the
/// snapshot here, clear what this server holds of the kind (the cached
/// answers of plugins a blog ran before), then bump
/// [`CacheKind::BlogPlugins`].
async fn reload_then_bump(pool: &PgPool) {
    if let Err(e) = reload(pool).await {
        tracing::warn!(error = %e, "failed to reload per blog plugin enabling after a change");
    }
    clear_then_bump(&[CacheKind::BlogPlugins]).await;
}

/// Refuse a plugin the catalogue does not hold (no `plugin_status` row).
async fn require_installed(pool: &PgPool, plugin: &str) -> Result<()> {
    if !super::status::is_installed(pool, plugin).await? {
        bail!("plugin {plugin:?} is not installed");
    }
    Ok(())
}

/// The stored policy of `plugin`, read from the database (not the snapshot),
/// so a service decides on what is stored now.
async fn stored_policy(conn: &mut sqlx::PgConnection, plugin: &str) -> Result<BlogPolicy> {
    let stored: Option<String> =
        sqlx::query_scalar("SELECT policy FROM plugin_blog_policy WHERE plugin = $1")
            .bind(plugin)
            .fetch_optional(&mut *conn)
            .await
            .context("failed to read the plugin's blog policy")?;
    Ok(stored
        .as_deref()
        .and_then(BlogPolicy::parse)
        .unwrap_or(BlogPolicy::Required))
}

/// Set how the catalogue plugin `plugin` is offered to blogs
/// (`trovato plugin policy`). An operator action: it changes which blogs run
/// the plugin at once, on every server, with no restart. Per blog rows are
/// kept across a change, so a plugin set back to a per blog policy runs
/// where it ran before. Returns whether the policy changed.
pub async fn set_policy(pool: &PgPool, plugin: &str, policy: BlogPolicy) -> Result<bool> {
    require_installed(pool, plugin).await?;
    let mut conn = pool.acquire().await?;
    let before = stored_policy(&mut conn, plugin).await?;
    sqlx::query(
        "INSERT INTO plugin_blog_policy (plugin, policy, updated_at) VALUES ($1, $2, $3) \
         ON CONFLICT (plugin) DO UPDATE SET policy = EXCLUDED.policy, \
         updated_at = EXCLUDED.updated_at",
    )
    .bind(plugin)
    .bind(policy.as_str())
    .bind(chrono::Utc::now().timestamp())
    .execute(&mut *conn)
    .await
    .context("failed to store the plugin's blog policy")?;
    drop(conn);
    reload_then_bump(pool).await;
    Ok(before != policy)
}

/// Store whether `plugin` runs on `blog`, for a plugin whose policy a blog
/// row decides.
async fn store_for_blog(pool: &PgPool, blog: Uuid, plugin: &str, enabled: bool) -> Result<bool> {
    let changed = sqlx::query(
        "INSERT INTO plugin_tenant (plugin, tenant_id, enabled, updated_at) \
         VALUES ($1, $2, $3, $4) \
         ON CONFLICT (plugin, tenant_id) DO UPDATE SET enabled = EXCLUDED.enabled, \
         updated_at = EXCLUDED.updated_at \
         WHERE plugin_tenant.enabled <> EXCLUDED.enabled",
    )
    .bind(plugin)
    .bind(blog)
    .bind(enabled)
    .bind(chrono::Utc::now().timestamp())
    .execute(pool)
    .await
    .context("failed to store the plugin's state on the blog")?
    .rows_affected()
        > 0;
    reload_then_bump(pool).await;
    Ok(changed)
}

/// The operator enables or disables the catalogue plugin `plugin` on the blog
/// `machine_name` (`trovato blog plugin enable|disable`). The only way an
/// [`BlogPolicy::OperatorAssigned`] plugin reaches a blog. A
/// [`BlogPolicy::Required`] plugin runs on every blog and a
/// [`BlogPolicy::NetworkOnly`] one on none, so neither is switched here.
/// Takes effect at once, on every server; the plugin's data on the blog is
/// kept either way. Returns whether the blog's state changed.
pub async fn set_for_blog(
    pool: &PgPool,
    machine_name: &str,
    plugin: &str,
    enabled: bool,
) -> Result<bool> {
    let blog = crate::services::blog_roles::find_blog(pool, machine_name).await?;
    require_installed(pool, plugin).await?;
    let mut conn = pool.acquire().await?;
    let policy = stored_policy(&mut conn, plugin).await?;
    drop(conn);
    match policy {
        BlogPolicy::Required => bail!(
            "{plugin} is required: it runs on every blog (change it with `trovato plugin policy`)"
        ),
        BlogPolicy::NetworkOnly => {
            bail!("{plugin} is network only: it never runs on a blog")
        }
        BlogPolicy::BlogChoice | BlogPolicy::OperatorAssigned => {}
    }
    store_for_blog(pool, blog.id, plugin, enabled).await
}

/// Why a blog's own role could not switch a plugin.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MemberRefusal {
    /// Not on a blog's own host: there is no blog to switch it on.
    #[error("not on a blog")]
    NotOnABlog,
    /// The member lacks [`ADMINISTER_BLOG_PLUGINS`] on the blog.
    #[error("access denied")]
    Denied,
    /// The blog is not offered this plugin: it is not in the catalogue, not
    /// enabled network wide, network only or operator assigned. Said the same
    /// way for each, so a blog learns nothing about plugins it is not offered.
    #[error("no such plugin")]
    NotOffered,
    /// The plugin is required on every blog.
    #[error("this plugin is required on every blog")]
    Required,
    /// Storing the change failed.
    #[error("the change could not be stored")]
    Failed,
}

/// A blog's own role enables or disables the catalogue plugin `plugin` on the
/// blog of the current request: what the blog's plugin screen will call. The
/// user must hold [`ADMINISTER_BLOG_PLUGINS`] there (the seeded owner role
/// does), the plugin must be enabled network wide (`installed`), and only a
/// [`BlogPolicy::BlogChoice`] plugin can be switched. Installing, upgrading
/// and removing plugin code is never a blog's: nothing here reaches it.
pub async fn set_by_member(
    pool: &PgPool,
    user: &crate::tap::UserContext,
    installed: &HashSet<String>,
    plugin: &str,
    enabled: bool,
) -> std::result::Result<bool, MemberRefusal> {
    let blog = crate::tenant_scope::blog_host_tenant().ok_or(MemberRefusal::NotOnABlog)?;
    if !user.can(ADMINISTER_BLOG_PLUGINS) {
        return Err(MemberRefusal::Denied);
    }
    if !installed.contains(plugin) {
        return Err(MemberRefusal::NotOffered);
    }
    let mut conn = pool.acquire().await.map_err(|_| MemberRefusal::Failed)?;
    let policy = stored_policy(&mut conn, plugin)
        .await
        .map_err(|_| MemberRefusal::Failed)?;
    drop(conn);
    match policy {
        BlogPolicy::BlogChoice => store_for_blog(pool, blog, plugin, enabled)
            .await
            .map_err(|_| MemberRefusal::Failed),
        BlogPolicy::Required => Err(MemberRefusal::Required),
        BlogPolicy::NetworkOnly | BlogPolicy::OperatorAssigned => Err(MemberRefusal::NotOffered),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn snapshot_with(policies: &[(&str, BlogPolicy)], enabled: &[(Uuid, &str)]) -> Snapshot {
        let mut snapshot = Snapshot::default();
        for (plugin, policy) in policies {
            snapshot.policies.insert((*plugin).to_string(), *policy);
        }
        for (blog, plugin) in enabled {
            snapshot
                .enabled
                .entry(*blog)
                .or_default()
                .insert((*plugin).to_string());
        }
        snapshot
    }

    #[test]
    fn each_policy_decides_a_blog_as_documented() {
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let snapshot = snapshot_with(
            &[
                ("choice", BlogPolicy::BlogChoice),
                ("required", BlogPolicy::Required),
                ("network", BlogPolicy::NetworkOnly),
                ("assigned", BlogPolicy::OperatorAssigned),
            ],
            &[
                (a, "choice"),
                (a, "assigned"),
                (a, "network"),
                (a, "required"),
            ],
        );
        assert!(snapshot.active_on(a, "choice"));
        assert!(
            !snapshot.active_on(b, "choice"),
            "off until the blog enables it"
        );
        assert!(snapshot.active_on(a, "required") && snapshot.active_on(b, "required"));
        assert!(!snapshot.active_on(a, "network"), "a row never runs it");
        assert!(snapshot.active_on(a, "assigned"));
        assert!(!snapshot.active_on(b, "assigned"));
        assert!(snapshot.active_on(b, "core"), "an unknown name is required");
    }

    #[test]
    fn a_policy_name_round_trips() {
        for policy in BlogPolicy::ALL {
            assert_eq!(BlogPolicy::parse(policy.as_str()), Some(policy));
        }
        assert_eq!(BlogPolicy::parse("sometimes"), None);
    }

    #[test]
    fn the_migration_admits_every_policy_and_grants_the_owner() {
        let migration = include_str!("../../migrations/20261231001200_plugin_tenant.sql");
        for policy in BlogPolicy::ALL {
            assert!(migration.contains(&format!("'{policy}'")), "{policy}");
        }
        assert!(migration.contains(&format!("'{ADMINISTER_BLOG_PLUGINS}'")));
        assert!(crate::services::blog_roles::OWNER_PERMISSIONS.contains(&ADMINISTER_BLOG_PLUGINS));
    }
}
