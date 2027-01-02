//! Plugins per site (hosted tenancy part 10, `docs/design/hosted-tenancy.md`,
//! "Plugins per site").
//!
//! The plugins an install has are the network's catalogue: the operator
//! installs, upgrades and removes their code, and enables or disables each
//! network wide (`plugin_status`), as on a single site. In `host` mode each
//! site then runs a catalogue plugin or not, decided by the plugin's
//! [`SitePolicy`] (`plugin_site_policy`, no row meaning [`SitePolicy::Required`])
//! and, for [`SitePolicy::SiteChoice`] and [`SitePolicy::OperatorAssigned`], the
//! site's own row in `plugin_tenant`.
//!
//! Every place a plugin can act on a request asks [`active_here`]: tap
//! dispatch ([`crate::tap::TapRegistry`]), the plugin gates and plugin served
//! routes ([`crate::state::AppState::is_plugin_enabled`]), the menu entries a
//! plugin declares, the gathers a plugin seeded, its static files, the
//! `plugin-api` host calls, and the audit trail. The answer comes from a
//! snapshot held in memory, loaded at startup in `host` mode and rebuilt on a
//! [`CacheKind::SitePlugins`] bump, so a request costs no query. On the
//! network host of a `host` mode install the network's own site (the default
//! tenant) is decided like any other site for a [`SitePolicy::SiteChoice`] or
//! [`SitePolicy::OperatorAssigned`] plugin, so a plugin assigned to one site
//! stays on that site; [`SitePolicy::Required`] and [`SitePolicy::NetworkOnly`]
//! plugins run there (BG52b). Outside a `host` mode request (a single site,
//! `header` mode, the CLI, a network wide job) every plugin enabled network
//! wide is active, exactly as before.
//!
//! Disabling a plugin on a site deletes nothing: its rows, variables and cache
//! entries on the site stay where they are, and enabling it again finds them.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result, bail};
use sqlx::PgPool;
use uuid::Uuid;

use crate::cache::generation::{CacheKind, bump};

/// The permission a site role holds to enable and disable, on its own site,
/// the catalogue plugins offered to sites ([`SitePolicy::SiteChoice`]).
/// Held by every site's seeded `owner` role.
pub const ADMINISTER_SITE_PLUGINS: &str = "administer site plugins";

/// How a catalogue plugin is offered to sites.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SitePolicy {
    /// Off on a site until the site enables it; the site may disable it again.
    SiteChoice,
    /// On for every site; no site can disable it. The default.
    Required,
    /// Never runs on a site's own host, and is never offered to a site.
    NetworkOnly,
    /// Runs only on the sites the operator enabled it for; no site's own
    /// roles see, enable or disable it, not even on a site it runs on.
    OperatorAssigned,
}

impl SitePolicy {
    /// Every policy, in the order the CLI lists them.
    pub const ALL: [SitePolicy; 4] = [
        SitePolicy::SiteChoice,
        SitePolicy::Required,
        SitePolicy::NetworkOnly,
        SitePolicy::OperatorAssigned,
    ];

    /// The stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            SitePolicy::SiteChoice => "site_choice",
            SitePolicy::Required => "required",
            SitePolicy::NetworkOnly => "network_only",
            SitePolicy::OperatorAssigned => "operator_assigned",
        }
    }

    /// The policy a stored name names.
    pub fn parse(name: &str) -> Option<SitePolicy> {
        Self::ALL.into_iter().find(|policy| policy.as_str() == name)
    }
}

impl std::fmt::Display for SitePolicy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Who stored a site's row in `plugin_tenant`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SetBy {
    /// The network operator (`trovato site plugin enable|disable`).
    Operator,
    /// One of the site's own roles ([`set_by_member`]).
    Site,
}

impl SetBy {
    fn as_str(self) -> &'static str {
        match self {
            SetBy::Operator => "operator",
            SetBy::Site => "site",
        }
    }
}

/// What the stored policies and per site rows say, held in memory.
#[derive(Debug, Default, PartialEq, Eq)]
struct Snapshot {
    /// Each plugin's policy; a plugin missing here is [`SitePolicy::Required`].
    policies: HashMap<String, SitePolicy>,
    /// The plugins each site has enabled (`plugin_tenant.enabled`), each with
    /// whether the operator enabled it there.
    enabled: HashMap<Uuid, HashMap<String, bool>>,
}

impl Snapshot {
    fn policy(&self, plugin: &str) -> SitePolicy {
        self.policies
            .get(plugin)
            .copied()
            .unwrap_or(SitePolicy::Required)
    }

    /// Whether `plugin` runs on the network host: the network's own site
    /// decides a plugin offered per site like any other site's would, and
    /// every other plugin runs there.
    fn active_on_network_host(&self, plugin: &str) -> bool {
        self.active_on_network_host_under(plugin, self.policy(plugin))
    }

    /// [`Self::active_on_network_host`], were `plugin`'s policy `policy`.
    fn active_on_network_host_under(&self, plugin: &str, policy: SitePolicy) -> bool {
        match policy {
            SitePolicy::Required | SitePolicy::NetworkOnly => true,
            SitePolicy::SiteChoice | SitePolicy::OperatorAssigned => {
                self.active_on_under(crate::models::tenant::DEFAULT_TENANT_ID, plugin, policy)
            }
        }
    }

    fn active_on(&self, site: Uuid, plugin: &str) -> bool {
        self.active_on_under(site, plugin, self.policy(plugin))
    }

    /// [`Self::active_on`], were `plugin`'s policy `policy`.
    fn active_on_under(&self, site: Uuid, plugin: &str, policy: SitePolicy) -> bool {
        let row = || {
            self.enabled
                .get(&site)
                .and_then(|plugins| plugins.get(plugin))
                .copied()
        };
        match policy {
            SitePolicy::Required => true,
            SitePolicy::NetworkOnly => false,
            SitePolicy::SiteChoice => row().is_some(),
            // Only the operator's own enabling counts: a site's role cannot
            // put an operator assigned plugin on its site, not even with a
            // row it stored while the plugin was `site_choice`.
            SitePolicy::OperatorAssigned => row() == Some(true),
        }
    }

    /// The sites whose stored rows make `plugin` run under its policy, by id.
    fn sites_running(&self, plugin: &str) -> Vec<Uuid> {
        self.sites_running_under(plugin, self.policy(plugin))
    }

    /// [`Self::sites_running`], were `plugin`'s policy `policy`.
    fn sites_running_under(&self, plugin: &str, policy: SitePolicy) -> Vec<Uuid> {
        if matches!(policy, SitePolicy::Required | SitePolicy::NetworkOnly) {
            return Vec::new();
        }
        let mut sites: Vec<Uuid> = self
            .enabled
            .keys()
            .copied()
            .filter(|site| self.active_on_under(*site, plugin, policy))
            .collect();
        sites.sort();
        sites
    }

    fn insert(&mut self, site: Uuid, plugin: String, by_operator: bool) {
        self.enabled
            .entry(site)
            .or_default()
            .insert(plugin, by_operator);
    }
}

/// The snapshot every request reads. Empty until [`reload`] runs, which
/// makes every plugin [`SitePolicy::Required`]: only `host` mode loads it,
/// and only a site's own host reads it.
///
/// One per process: a server has one application state, and every state in
/// a process (the tests build several) reads the same database.
static SNAPSHOT: RwLock<Option<Arc<Snapshot>>> = RwLock::new(None);

/// Raised each time [`reload`] publishes a snapshot that differs from the
/// one before, after publishing it. A decision cached from the plugins a site
/// runs (`tap_field_access`) carries the epoch it was made under, read before
/// the decision, so one made under an older snapshot is never read again.
static EPOCH: AtomicU64 = AtomicU64::new(0);

/// Held across a whole [`reload`], read and publish, so a slower reload that
/// read the rows earlier cannot replace what a later one published.
static RELOADING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn snapshot() -> Arc<Snapshot> {
    SNAPSHOT
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
        .unwrap_or_default()
}

/// Publish `next`, raising [`EPOCH`] when it differs from what was held.
/// Returns whether it differed.
fn publish(next: Snapshot) -> bool {
    let mut held = SNAPSHOT
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let changed = held.as_deref() != Some(&next);
    if changed {
        *held = Some(Arc::new(next));
        drop(held);
        EPOCH.fetch_add(1, Ordering::SeqCst);
    }
    changed
}

/// The snapshot's epoch: changes whenever which plugins a site runs may have.
pub fn epoch() -> u64 {
    EPOCH.load(Ordering::SeqCst)
}

/// Read the stored policies and per site rows into memory, replacing what
/// was held. On a failed read the old snapshot stays in use. Reloads run one
/// at a time, so the last to finish holds what was stored last. Returns
/// whether what is held changed.
pub async fn reload(pool: &PgPool) -> Result<bool> {
    let _turn = RELOADING.lock().await;
    Ok(publish(read_stored(pool).await?))
}

/// [`reload`] in a process that has not read them yet, as a command has not. A
/// running `host` mode server read them at start and hears of every change, so
/// there this asks the database nothing.
pub(crate) async fn load_once(pool: &PgPool) -> Result<()> {
    let loaded = SNAPSHOT
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .is_some();
    if !loaded {
        reload(pool).await?;
    }
    Ok(())
}

/// What the stored policies and per site rows say now, read from the
/// database.
async fn read_stored(pool: &PgPool) -> Result<Snapshot> {
    let policies: Vec<(String, String)> =
        sqlx::query_as("SELECT plugin, policy FROM plugin_site_policy")
            .fetch_all(pool)
            .await
            .context("failed to read plugin site policies")?;
    let rows: Vec<(String, Uuid, bool)> = sqlx::query_as(
        "SELECT plugin, tenant_id, set_by = 'operator' FROM plugin_tenant WHERE enabled",
    )
    .fetch_all(pool)
    .await
    .context("failed to read per site plugin enabling")?;
    let mut next = Snapshot::default();
    for (plugin, policy) in policies {
        // The column's CHECK admits only the four names.
        if let Some(policy) = SitePolicy::parse(&policy) {
            next.policies.insert(plugin, policy);
        }
    }
    for (plugin, tenant, by_operator) in rows {
        next.insert(tenant, plugin, by_operator);
    }
    Ok(next)
}

/// Add `policies` and operator `enabled` (site, plugin) rows to the snapshot,
/// as a reload would find them. For unit tests of the readers; each test
/// names plugins of its own, so tests running at once do not disturb each
/// other.
#[cfg(test)]
pub(crate) fn set_for_tests(policies: &[(&str, SitePolicy)], enabled: &[(Uuid, &str)]) {
    // Read and replaced under one write lock, so two tests adding at once
    // both land.
    let mut held = SNAPSHOT
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let mut next = held
        .as_deref()
        .map_or_else(Snapshot::default, |held| Snapshot {
            policies: held.policies.clone(),
            enabled: held.enabled.clone(),
        });
    for (plugin, policy) in policies {
        next.policies.insert((*plugin).to_string(), *policy);
    }
    for (site, plugin) in enabled {
        next.insert(*site, (*plugin).to_string(), true);
    }
    *held = Some(Arc::new(next));
    drop(held);
    EPOCH.fetch_add(1, Ordering::SeqCst);
}

/// Whether `plugin` runs on `site` (its network wide status aside).
pub fn active_on(site: Uuid, plugin: &str) -> bool {
    snapshot().active_on(site, plugin)
}

/// Whether `plugin` runs in the current scope: on a site's own host (a
/// request there, or a job enqueued from it), as the site's enabling says;
/// on the network host, as the network's own site's enabling says for a
/// plugin offered per site, and always for any other; outside a `host` mode
/// request, always. A name the catalogue does not hold (`core`, a kernel
/// owner) is [`SitePolicy::Required`], so it is always active.
pub fn active_here(plugin: &str) -> bool {
    here().is_none_or(|here| here.runs(plugin))
}

/// The plugins the current host runs, read once for many questions: what a
/// caller asking about several plugins in a row (every handler of a tap)
/// holds, rather than reading the scope and the snapshot for each.
pub struct Here {
    /// The site, `None` on the network host.
    site: Option<Uuid>,
    snapshot: Arc<Snapshot>,
}

impl Here {
    /// Whether this host runs `plugin`, as [`active_here`] says.
    pub fn runs(&self, plugin: &str) -> bool {
        match self.site {
            Some(site) => self.snapshot.active_on(site, plugin),
            None => self.snapshot.active_on_network_host(plugin),
        }
    }
}

/// The host of the current scope with its plugins: a site's own host or the
/// network host. `None` outside a `host` mode request (a single site,
/// `header` mode, the CLI, a network wide job), where every plugin is active.
pub fn here() -> Option<Here> {
    crate::tenant_scope::current().map(|scope| Here {
        site: (!scope.network_host).then_some(scope.tenant),
        snapshot: snapshot(),
    })
}

/// `plugin`'s policy as held in memory.
pub fn policy_of(plugin: &str) -> SitePolicy {
    snapshot().policy(plugin)
}

/// The sites `plugin` runs on because of a per site row, by id, as held in
/// memory: for a [`SitePolicy::SiteChoice`] plugin the sites that enabled it
/// (or the operator enabled it on), for a [`SitePolicy::OperatorAssigned`]
/// one the sites the operator enabled it on. Empty for a
/// [`SitePolicy::Required`] plugin, which runs on every site without a row,
/// and for a [`SitePolicy::NetworkOnly`] one, which runs on none. What the
/// network admin's plugin screen lists.
pub fn sites_running(plugin: &str) -> Vec<Uuid> {
    snapshot().sites_running(plugin)
}

/// [`sites_running`], were `plugin`'s policy `policy`: what a policy change
/// would leave running, before it is stored.
pub fn sites_running_under(plugin: &str, policy: SitePolicy) -> Vec<Uuid> {
    snapshot().sites_running_under(plugin, policy)
}

/// Whether the network host would run `plugin` were its policy `policy`.
pub fn network_host_runs_under(plugin: &str, policy: SitePolicy) -> bool {
    snapshot().active_on_network_host_under(plugin, policy)
}

/// One catalogue plugin as a site's own roles see it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offered {
    /// The plugin's name.
    pub plugin: String,
    /// Whether it runs on the site.
    pub enabled: bool,
    /// Whether the site may switch it: [`SitePolicy::SiteChoice`] only; a
    /// [`SitePolicy::Required`] plugin is listed as on and fixed.
    pub switchable: bool,
}

/// The catalogue plugins `site`'s own roles see: every plugin in `installed`
/// (the plugins enabled network wide) that is [`SitePolicy::SiteChoice`] or
/// [`SitePolicy::Required`], sorted by name. A [`SitePolicy::NetworkOnly`] or
/// [`SitePolicy::OperatorAssigned`] plugin is never listed, even on a site it
/// runs on.
pub fn offered_to(site: Uuid, installed: &HashSet<String>) -> Vec<Offered> {
    let snapshot = snapshot();
    let mut offered: Vec<Offered> = installed
        .iter()
        .filter_map(|plugin| match snapshot.policy(plugin) {
            SitePolicy::SiteChoice => Some(Offered {
                plugin: plugin.clone(),
                enabled: snapshot.active_on(site, plugin),
                switchable: true,
            }),
            SitePolicy::Required => Some(Offered {
                plugin: plugin.clone(),
                enabled: true,
                switchable: false,
            }),
            SitePolicy::NetworkOnly | SitePolicy::OperatorAssigned => None,
        })
        .collect();
    offered.sort_by(|a, b| a.plugin.cmp(&b.plugin));
    offered
}

/// Apply a stored change on this server at once and tell the others: reload
/// the snapshot here, drop the cached menus (their words are the content
/// translation plugin's), queue a purge of every page the edge cache holds (a
/// cached page may carry what the plugin rendered, or lack it, and pages
/// carry no site tag), then bump [`CacheKind::SitePlugins`] for every
/// server. Nothing is done for a change that stored nothing new.
async fn apply_change(pool: &PgPool, changed: bool) {
    if !changed {
        return;
    }
    if let Err(e) = reload(pool).await {
        tracing::warn!(error = %e, "failed to reload per site plugin enabling after a change");
    }
    // After the reload: menus that began to load with the old plugins are not kept.
    crate::menu::clear_local_config_menus();
    crate::edge_cache::purge_everything();
    bump(CacheKind::SitePlugins);
}

/// Refuse a plugin the catalogue does not hold (no `plugin_status` row).
async fn require_installed(pool: &PgPool, plugin: &str) -> Result<()> {
    if !super::status::is_installed(pool, plugin).await? {
        bail!("plugin {plugin:?} is not installed");
    }
    Ok(())
}

/// The stored policy of `plugin`, read from the database (not the snapshot)
/// and held with a share lock until `conn`'s transaction ends: a policy
/// change waits for a switch decided on the policy it replaces, and a switch
/// waiting on a policy change decides on the new one.
async fn locked_policy(conn: &mut sqlx::PgConnection, plugin: &str) -> Result<SitePolicy> {
    let stored: Option<String> =
        sqlx::query_scalar("SELECT policy FROM plugin_site_policy WHERE plugin = $1 FOR SHARE")
            .bind(plugin)
            .fetch_optional(&mut *conn)
            .await
            .context("failed to read the plugin's site policy")?;
    Ok(stored
        .as_deref()
        .and_then(SitePolicy::parse)
        .unwrap_or(SitePolicy::Required))
}

/// The stored policy of `plugin`, read from the database (not the snapshot):
/// [`SitePolicy::Required`] when none is stored.
pub async fn stored_policy(pool: &PgPool, plugin: &str) -> Result<SitePolicy> {
    let mut conn = pool.acquire().await?;
    locked_policy(&mut conn, plugin).await
}

/// Set how the catalogue plugin `plugin` is offered to sites
/// (`trovato plugin policy`). An operator action: it changes which sites run
/// the plugin at once, on every server, with no restart. Per site rows are
/// kept across a change, so a plugin set back to a per site policy runs
/// where it ran before; an [`SitePolicy::OperatorAssigned`] plugin runs only
/// where the operator's own rows enable it. Returns whether the policy
/// changed.
pub async fn set_policy(pool: &PgPool, plugin: &str, policy: SitePolicy) -> Result<bool> {
    require_installed(pool, plugin).await?;
    let mut tx = pool.begin().await?;
    // Locked until the commit: a site's switch decided on the policy this
    // replaces finishes first, and one that waits decides on this one.
    let before: Option<String> =
        sqlx::query_scalar("SELECT policy FROM plugin_site_policy WHERE plugin = $1 FOR UPDATE")
            .bind(plugin)
            .fetch_optional(&mut *tx)
            .await
            .context("failed to read the plugin's site policy")?;
    let before = before
        .as_deref()
        .and_then(SitePolicy::parse)
        .unwrap_or(SitePolicy::Required);
    sqlx::query(
        "INSERT INTO plugin_site_policy (plugin, policy, updated_at) VALUES ($1, $2, $3) \
         ON CONFLICT (plugin) DO UPDATE SET policy = EXCLUDED.policy, \
         updated_at = EXCLUDED.updated_at",
    )
    .bind(plugin)
    .bind(policy.as_str())
    .bind(chrono::Utc::now().timestamp())
    .execute(&mut *tx)
    .await
    .context("failed to store the plugin's site policy")?;
    tx.commit()
        .await
        .context("failed to store the plugin's site policy")?;
    let changed = before != policy;
    apply_change(pool, changed).await;
    Ok(changed)
}

/// Why [`set_policies`] stored nothing.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PoliciesRefusal {
    /// These plugins' policies are no longer the ones the caller read: each
    /// was changed by someone else since.
    #[error("changed since they were read: {}", .0.join(", "))]
    Stale(Vec<String>),
}

/// One policy change for [`set_policies`]: the plugin, the policy the caller
/// read, and the one to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyChange {
    /// The catalogue plugin.
    pub plugin: String,
    /// Its policy as the caller last read it.
    pub was: SitePolicy,
    /// The policy to store.
    pub policy: SitePolicy,
}

/// Store several policy changes at once, all or none: in one transaction,
/// each plugin's row locked, and only when every plugin's stored policy is
/// still the one the caller read (`was`). Otherwise nothing is stored and the
/// error is a [`PoliciesRefusal::Stale`] naming the plugins changed since,
/// so a form opened before another administrator's save cannot undo it.
/// The snapshot is reloaded and the edge cache purged once, after the commit.
/// Returns how many policies changed.
pub async fn set_policies(pool: &PgPool, changes: &[PolicyChange]) -> Result<usize> {
    for change in changes {
        require_installed(pool, &change.plugin).await?;
    }
    let mut tx = pool.begin().await?;
    let mut stale = Vec::new();
    let mut changed = 0;
    for change in changes {
        let stored: Option<String> = sqlx::query_scalar(
            "SELECT policy FROM plugin_site_policy WHERE plugin = $1 FOR UPDATE",
        )
        .bind(&change.plugin)
        .fetch_optional(&mut *tx)
        .await
        .context("failed to read the plugin's site policy")?;
        let stored = stored
            .as_deref()
            .and_then(SitePolicy::parse)
            .unwrap_or(SitePolicy::Required);
        if stored != change.was {
            stale.push(change.plugin.clone());
            continue;
        }
        if stored == change.policy {
            continue;
        }
        sqlx::query(
            "INSERT INTO plugin_site_policy (plugin, policy, updated_at) VALUES ($1, $2, $3) \
             ON CONFLICT (plugin) DO UPDATE SET policy = EXCLUDED.policy, \
             updated_at = EXCLUDED.updated_at",
        )
        .bind(&change.plugin)
        .bind(change.policy.as_str())
        .bind(chrono::Utc::now().timestamp())
        .execute(&mut *tx)
        .await
        .context("failed to store the plugin's site policy")?;
        changed += 1;
    }
    if !stale.is_empty() {
        tx.rollback().await.ok();
        return Err(PoliciesRefusal::Stale(stale).into());
    }
    tx.commit()
        .await
        .context("failed to store the plugins' site policies")?;
    apply_change(pool, changed > 0).await;
    Ok(changed)
}

/// Store, in `tx`, whether `plugin` runs on `site` and who said so.
async fn store_for_site(
    tx: &mut sqlx::PgConnection,
    site: Uuid,
    plugin: &str,
    enabled: bool,
    by: SetBy,
) -> Result<bool> {
    Ok(sqlx::query(
        "INSERT INTO plugin_tenant (plugin, tenant_id, enabled, set_by, updated_at) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (plugin, tenant_id) DO UPDATE SET enabled = EXCLUDED.enabled, \
         set_by = EXCLUDED.set_by, updated_at = EXCLUDED.updated_at \
         WHERE plugin_tenant.enabled <> EXCLUDED.enabled \
         OR plugin_tenant.set_by <> EXCLUDED.set_by",
    )
    .bind(plugin)
    .bind(site)
    .bind(enabled)
    .bind(by.as_str())
    .bind(chrono::Utc::now().timestamp())
    .execute(&mut *tx)
    .await
    .context("failed to store the plugin's state on the site")?
    .rows_affected()
        > 0)
}

/// The operator enables or disables the catalogue plugin `plugin` on the site
/// `machine_name` (`trovato site plugin enable|disable`). The only way an
/// [`SitePolicy::OperatorAssigned`] plugin reaches a site. `machine_name` may
/// name the network's own site (the default tenant), which is what the
/// network host runs. A
/// [`SitePolicy::Required`] plugin runs on every site and a
/// [`SitePolicy::NetworkOnly`] one on none, so neither is switched here.
/// Takes effect at once, on every server; the plugin's data on the site is
/// kept either way. Returns whether the site's stored state changed.
pub async fn set_for_site(
    pool: &PgPool,
    machine_name: &str,
    plugin: &str,
    enabled: bool,
) -> Result<bool> {
    let site = crate::models::tenant::Tenant::find_by_machine_name(pool, machine_name)
        .await?
        .with_context(|| format!("no such site: {machine_name}"))?;
    require_installed(pool, plugin).await?;
    let mut tx = pool.begin().await?;
    match locked_policy(&mut tx, plugin).await? {
        SitePolicy::Required => bail!(
            "{plugin} is required: it runs on every site (change it with `trovato plugin policy`)"
        ),
        SitePolicy::NetworkOnly => {
            bail!("{plugin} is network only: it never runs on a site")
        }
        SitePolicy::SiteChoice | SitePolicy::OperatorAssigned => {}
    }
    let changed = store_for_site(&mut tx, site.id, plugin, enabled, SetBy::Operator).await?;
    tx.commit()
        .await
        .context("failed to store the plugin's state on the site")?;
    apply_change(pool, changed).await;
    Ok(changed)
}

/// A plugin refused on a site because another plugin running there already
/// serves one of its route shapes (BG53): two plugins declaring `/group/:id`
/// and `/group/:slug` can each be assigned to sites of their own, not both
/// to one ([`enable_for_site`]).
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "{plugin} cannot run on {site}: {other} already serves {route} there. \
     Disable {other} on {site} first."
)]
pub struct RouteShapeTaken {
    /// The plugin being enabled.
    pub plugin: String,
    /// The site's machine name.
    pub site: String,
    /// The plugin that runs on the site and serves the shape.
    pub other: String,
    /// `METHOD /path` as `other` declared it.
    pub route: String,
}

/// The operator enables the catalogue plugin `plugin` on the site
/// `machine_name`: [`set_for_site`], refused before any write with
/// [`RouteShapeTaken`] when another plugin enabled network wide and running
/// on the site serves a route of the same method and shape there (`menus`,
/// the plugins' menu entries; `skips`, the routes the live routes do not
/// serve, which neither plugin serves). What `trovato site plugin enable`
/// and the network admin screen's assign both call. Returns whether the
/// site's stored state changed.
///
/// Two such enables on one site are decided one at a time, under a lock
/// held from the check through the write, so two plugins of one shape
/// enabled on a site at once cannot both pass the check.
pub async fn enable_for_site(
    pool: &PgPool,
    machine_name: &str,
    plugin: &str,
    menus: &[crate::menu::MenuDefinition],
    skips: &crate::routes::live::PluginRouteSkips,
) -> Result<bool> {
    // `default`, the network's own site, names the network host, as in
    // [`set_for_site`].
    let site = crate::models::tenant::Tenant::find_by_machine_name(pool, machine_name)
        .await?
        .with_context(|| format!("no such site: {machine_name}"))?;
    let shared = crate::routes::plugin_api::shapes_shared_with(menus, plugin, &skips.on(site.id));
    if shared.is_empty() {
        return set_for_site(pool, machine_name, plugin, true).await;
    }
    // Held until this transaction ends, which it does when this returns
    // (or is dropped): the check below and `set_for_site`'s write are one
    // step to any other enable on this site that shares a shape.
    let mut turn = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(format!("site_plugins_enable:{}", site.id))
        .execute(&mut *turn)
        .await
        .context("failed to take the site's plugin enabling lock")?;
    let stored = read_stored(pool).await?;
    let enabled: HashSet<String> = super::status::get_enabled_names(pool)
        .await?
        .into_iter()
        .collect();
    if let Some((other, route)) = shared.into_iter().find(|(other, _)| {
        enabled.contains(other)
            && if site.id == crate::models::tenant::DEFAULT_TENANT_ID {
                stored.active_on_network_host(other)
            } else {
                stored.active_on(site.id, other)
            }
    }) {
        return Err(RouteShapeTaken {
            plugin: plugin.to_string(),
            site: machine_name.to_string(),
            other,
            route,
        }
        .into());
    }
    let changed = set_for_site(pool, machine_name, plugin, true).await?;
    turn.commit().await?;
    Ok(changed)
}

/// Why a site's own role could not switch a plugin.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MemberRefusal {
    /// Not on a site's own host: there is no site to switch it on.
    #[error("not on a site")]
    NotOnASite,
    /// The member lacks [`ADMINISTER_SITE_PLUGINS`] on the site.
    #[error("access denied")]
    Denied,
    /// The site is not offered this plugin: it is not in the catalogue, not
    /// enabled network wide, network only or operator assigned. Said the same
    /// way for each, so a site learns nothing about plugins it is not offered.
    #[error("no such plugin")]
    NotOffered,
    /// The plugin is required on every site.
    #[error("this plugin is required on every site")]
    Required,
    /// Storing the change failed.
    #[error("the change could not be stored")]
    Failed,
}

/// A site's own role enables or disables the catalogue plugin `plugin` on the
/// site of the current request: what the site's plugin screen will call. The
/// user must hold [`ADMINISTER_SITE_PLUGINS`] there (the seeded owner role
/// does), the plugin must be enabled network wide (`installed`), and only a
/// [`SitePolicy::SiteChoice`] plugin can be switched. Installing, upgrading
/// and removing plugin code is never a site's: nothing here reaches it.
pub async fn set_by_member(
    pool: &PgPool,
    user: &crate::tap::UserContext,
    installed: &HashSet<String>,
    plugin: &str,
    enabled: bool,
) -> std::result::Result<bool, MemberRefusal> {
    let site = crate::tenant_scope::site_host_tenant().ok_or(MemberRefusal::NotOnASite)?;
    if !user.can(ADMINISTER_SITE_PLUGINS) {
        return Err(MemberRefusal::Denied);
    }
    if !installed.contains(plugin) {
        return Err(MemberRefusal::NotOffered);
    }
    let mut tx = pool.begin().await.map_err(|_| MemberRefusal::Failed)?;
    // Decided and stored under the policy's share lock: an operator's policy
    // change waits for this switch, or this switch for it and then refuses.
    match locked_policy(&mut tx, plugin)
        .await
        .map_err(|_| MemberRefusal::Failed)?
    {
        SitePolicy::SiteChoice => {}
        SitePolicy::Required => return Err(MemberRefusal::Required),
        SitePolicy::NetworkOnly | SitePolicy::OperatorAssigned => {
            return Err(MemberRefusal::NotOffered);
        }
    }
    let changed = store_for_site(&mut tx, site, plugin, enabled, SetBy::Site)
        .await
        .map_err(|_| MemberRefusal::Failed)?;
    tx.commit().await.map_err(|_| MemberRefusal::Failed)?;
    apply_change(pool, changed).await;
    Ok(changed)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn snapshot_with(policies: &[(&str, SitePolicy)], enabled: &[(Uuid, &str)]) -> Snapshot {
        let mut snapshot = Snapshot::default();
        for (plugin, policy) in policies {
            snapshot.policies.insert((*plugin).to_string(), *policy);
        }
        for (site, plugin) in enabled {
            snapshot.insert(*site, (*plugin).to_string(), true);
        }
        snapshot
    }

    #[test]
    fn the_sites_a_plugin_runs_on_follow_its_policy_and_who_enabled_it() {
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let mut snapshot = snapshot_with(
            &[
                ("chosen", SitePolicy::SiteChoice),
                ("assigned", SitePolicy::OperatorAssigned),
                ("only", SitePolicy::NetworkOnly),
            ],
            &[(a, "chosen"), (a, "assigned"), (a, "only"), (a, "fixed")],
        );
        // A row the site stored counts for its choice, never for an operator
        // assigned plugin.
        snapshot.insert(b, "chosen".to_string(), false);
        snapshot.insert(b, "assigned".to_string(), false);
        let mut both = vec![a, b];
        both.sort();
        assert_eq!(snapshot.sites_running("chosen"), both);
        assert_eq!(snapshot.sites_running("assigned"), vec![a]);
        assert!(snapshot.sites_running("only").is_empty());
        assert!(
            snapshot.sites_running("fixed").is_empty(),
            "required runs everywhere, with or without a row"
        );
    }

    /// The network host decides a plugin offered per site by the network's
    /// own site's row, and runs every other plugin (BG52b).
    #[test]
    fn each_policy_decides_the_network_host() {
        let network = crate::models::tenant::DEFAULT_TENANT_ID;
        let policies = [
            ("choice", SitePolicy::SiteChoice),
            ("required", SitePolicy::Required),
            ("network", SitePolicy::NetworkOnly),
            ("assigned", SitePolicy::OperatorAssigned),
        ];
        let without = snapshot_with(&policies, &[]);
        let with = snapshot_with(&policies, &[(network, "choice"), (network, "assigned")]);
        for (plugin, expected_without, expected_with) in [
            ("choice", false, true),
            ("required", true, true),
            ("network", true, true),
            ("assigned", false, true),
            ("unlisted", true, true),
        ] {
            assert_eq!(
                without.active_on_network_host(plugin),
                expected_without,
                "{plugin}"
            );
            assert_eq!(
                with.active_on_network_host(plugin),
                expected_with,
                "{plugin}"
            );
        }
    }

    #[test]
    fn each_policy_decides_a_site_as_documented() {
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let snapshot = snapshot_with(
            &[
                ("choice", SitePolicy::SiteChoice),
                ("required", SitePolicy::Required),
                ("network", SitePolicy::NetworkOnly),
                ("assigned", SitePolicy::OperatorAssigned),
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
            "off until the site enables it"
        );
        assert!(snapshot.active_on(a, "required") && snapshot.active_on(b, "required"));
        assert!(!snapshot.active_on(a, "network"), "a row never runs it");
        assert!(snapshot.active_on(a, "assigned"));
        assert!(!snapshot.active_on(b, "assigned"));
        assert!(snapshot.active_on(b, "core"), "an unknown name is required");
    }

    #[test]
    fn a_policy_name_round_trips() {
        for policy in SitePolicy::ALL {
            assert_eq!(SitePolicy::parse(policy.as_str()), Some(policy));
        }
        assert_eq!(SitePolicy::parse("sometimes"), None);
    }

    #[test]
    fn the_migration_admits_every_policy_and_grants_the_owner() {
        // The policies are checked by the BG69 migration, which renamed
        // `blog_choice`; the owner's grant is the part 10 migration's, under
        // the name BG69 gave it.
        let rename = crate::services::site_roles::SITE_RENAME_MIGRATION;
        for policy in SitePolicy::ALL {
            assert!(rename.contains(&format!("'{policy}'")), "{policy}");
        }
        let migration = crate::services::site_roles::with_site_permission_names(include_str!(
            "../../migrations/20261231001300_plugin_tenant.sql"
        ));
        assert!(migration.contains(&format!("'{ADMINISTER_SITE_PLUGINS}'")));
        assert!(crate::services::site_roles::OWNER_PERMISSIONS.contains(&ADMINISTER_SITE_PLUGINS));
    }

    /// A row a site's own role stored while the plugin was `site_choice`
    /// runs it there; once the operator makes the plugin `operator_assigned`
    /// only the operator's own rows do.
    #[test]
    fn only_the_operators_rows_assign_a_plugin() {
        let (by_site, by_operator) = (Uuid::now_v7(), Uuid::now_v7());
        let mut snapshot = Snapshot::default();
        snapshot.insert(by_site, "plugin".to_string(), false);
        snapshot.insert(by_operator, "plugin".to_string(), true);
        snapshot
            .policies
            .insert("plugin".to_string(), SitePolicy::SiteChoice);
        assert!(snapshot.active_on(by_site, "plugin"));
        assert!(snapshot.active_on(by_operator, "plugin"));
        snapshot
            .policies
            .insert("plugin".to_string(), SitePolicy::OperatorAssigned);
        assert!(
            !snapshot.active_on(by_site, "plugin"),
            "a site's own row assigned it"
        );
        assert!(snapshot.active_on(by_operator, "plugin"));
    }

    /// `active_here` and `here` answer for the site of the scope, and for
    /// every plugin off a site's own host; a published change raises the
    /// epoch.
    #[tokio::test]
    async fn the_scope_decides_and_a_change_raises_the_epoch() {
        use crate::tenant_scope::{Scope, scope};
        let (a, b) = (Uuid::now_v7(), Uuid::now_v7());
        let before = epoch();
        set_for_tests(
            &[("bg4m_unit_here", SitePolicy::SiteChoice)],
            &[(a, "bg4m_unit_here")],
        );
        assert!(epoch() > before, "a change kept the epoch");
        let on = |site: Uuid, network_host: bool| {
            scope(
                Scope {
                    tenant: site,
                    network_host,
                },
                async {
                    (
                        active_here("bg4m_unit_here"),
                        here().map(|here| here.runs("bg4m_unit_here")),
                    )
                },
            )
        };
        assert_eq!(
            on(a, false).await,
            (true, Some(true)),
            "the site that runs it"
        );
        assert_eq!(
            on(b, false).await,
            (false, Some(false)),
            "a site that does not"
        );
        // The network host decides for the network's own site (BG52b): not
        // enabled there, a site choice plugin does not run.
        let network = crate::models::tenant::DEFAULT_TENANT_ID;
        assert_eq!(
            on(network, true).await,
            (false, Some(false)),
            "the network host, not enabled for the network's own site"
        );
        set_for_tests(&[], &[(network, "bg4m_unit_here")]);
        assert_eq!(
            on(network, true).await,
            (true, Some(true)),
            "the network host, enabled for the network's own site"
        );
        assert!(active_here("bg4m_unit_here"), "outside a scope");
        assert!(here().is_none());
    }
}
