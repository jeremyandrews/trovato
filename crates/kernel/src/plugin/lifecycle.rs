//! Enabling, disabling and uninstalling a plugin, and the lifecycle taps each
//! calls (B611a).
//!
//! Every path that performs one of these actions comes through here: the
//! plugin admin (`/admin/plugins`), `trovato plugin install|enable|disable|
//! uninstall`, the per site switches (`trovato site plugin`, the network
//! admin's site screen and a site's own plugin screen). Each function stores
//! the change and calls the plugin's tap at the moment the contract
//! (`crates/wit/kernel.wit`) names:
//!
//! - `tap_enable` runs after the plugin's status becomes enabled, after
//!   `tap_install` on a first enable, once on each site the plugin then runs
//!   on, in that site's scope. An `Err(reason)` puts the plugin back as it was
//!   (disabled) and the reason is shown.
//! - `tap_disable` runs before the status becomes disabled, on the same
//!   sites. An `Err(reason)` is logged and shown, and the plugin is disabled
//!   anyway: a broken plugin must never be impossible to turn off.
//! - `tap_uninstall` runs once, before the kernel drops the tables the
//!   plugin's migrations created and forgets those migrations, and only for a
//!   plugin disabled everywhere. An `Err` is logged and shown, and the
//!   uninstall completes. The plugin stays installed and disabled, as if
//!   never enabled: its next enable sets it up afresh (migrations,
//!   `tap_install`, `tap_enable`), and no start enables it again on its own.
//!
//! Each action holds the plugin's lifecycle lock (a Postgres advisory lock
//! named for the plugin) from its first check to its last write, so two
//! administrators, a CLI and a starting server never run one plugin's taps
//! twice or uninstall a plugin another is enabling.
//!
//! The running server keeps the plugins it loaded at boot; a status change
//! still reaches each server's loaded set when it restarts. So a lifecycle
//! tap is called on the plugin compiled for the call when no server has it
//! loaded ([`super::PluginRuntime::compile_detached`]), with the same services any
//! tap gets ([`AppState::tap_services`]) and no user.
//!
//! Outside `host` mode there is one site, so a network wide enable or disable
//! calls its tap once. In `host` mode it calls it once on the network host
//! when that runs the plugin and once on each site that runs it
//! ([`site_plugins`]); a per site switch calls it on that site alone, and a
//! change of the plugin's site policy calls it on each site the change adds
//! or removes.

use std::collections::{BTreeSet, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use sea_query::{Alias, PostgresQueryBuilder, Table};
use sqlx::AssertSqlSafe;
use uuid::Uuid;

use super::discovery;
use super::site_plugins::{self, MemberRefusal, PolicyChange, SitePolicy};
use super::{CompiledPlugin, PluginInfo, migration, permission_registry, status};
use crate::models::tenant::DEFAULT_TENANT_ID;
use crate::state::AppState;
use crate::tap::{LifecycleCall, RequestState, UserContext};
use crate::tenant_scope::{self, Scope};

/// Why a lifecycle action did not happen.
#[derive(Debug, thiserror::Error)]
pub enum LifecycleError {
    /// No `plugin_status` row: the plugin is not installed.
    #[error("plugin '{0}' is not installed")]
    NotInstalled(String),
    /// The plugin's files are not in any plugins directory.
    #[error("plugin '{0}' was not found in the plugins directories")]
    NotFound(String),
    /// The action is refused before anything changes (a dependency that is
    /// not enabled, a slot the plugin fills, an incompatible API version, an
    /// uninstall of a plugin still enabled): the reason, as shown.
    #[error("{0}")]
    Refused(String),
    /// `tap_enable` returned `Err(reason)` or failed: the plugin was left
    /// disabled.
    #[error("{plugin} was not enabled: its tap_enable failed: {reason}")]
    EnableFailed {
        /// The plugin.
        plugin: String,
        /// What the tap said.
        reason: String,
    },
    /// Anything else: a query, a migration, a compile.
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

/// What a lifecycle action did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// Whether the stored state changed; `false` for an action that was
    /// already done (enabling an enabled plugin), which calls no tap.
    pub changed: bool,
    /// Each failed `tap_disable` or `tap_uninstall`, as `site: reason` (or
    /// the reason alone outside `host` mode): logged, and shown beside the
    /// completed action.
    pub warnings: Vec<String>,
}

/// One place a lifecycle tap runs: `None` with no scope (outside `host`
/// mode), else a site, or the network host for the default tenant.
type Where = Option<Scope>;

fn site_scope(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: tenant == DEFAULT_TENANT_ID,
    }
}

/// How a failure on `place` reads in a warning.
fn on(place: Where, reason: &str) -> String {
    match place {
        Some(scope) if scope.tenant != DEFAULT_TENANT_ID => {
            format!("on site {}: {reason}", scope.tenant)
        }
        _ => reason.to_string(),
    }
}

fn host_mode(state: &AppState) -> bool {
    matches!(
        state.runtime().tenant_resolution,
        crate::middleware::TenantResolution::Host
    )
}

/// The warning for a tap that could not be called because the plugin's
/// files are not on the plugin search path.
fn not_found_warning(plugin: &str) -> String {
    format!("it was not called: no files for {plugin} are on the plugin search path")
}

/// Plugins' lifecycle locks, held on a connection of their own until
/// [`Held::release`] (or, should the action's future be dropped, until that
/// connection closes and the server ends its session).
///
/// The connection is opened beside the pool, not taken from it: the action
/// runs the plugin's taps, whose host calls take pool connections, and a lock
/// holding one of a small or busy pool's connections would leave a tap
/// waiting on the pool for as long as the pool is full.
struct Held(sqlx::PgConnection);

impl Held {
    async fn release(self) {
        use sqlx::Connection;
        // Closing the session releases every lock it holds.
        if let Err(e) = self.0.close().await {
            tracing::warn!(error = %e, "failed to release a plugin lifecycle lock");
        }
    }
}

/// Take the lifecycle locks of `plugins`, in the order given, on a
/// connection of their own, waiting for an action on any of them in another
/// request or process to finish.
async fn hold(state: &AppState, plugins: &[&str]) -> anyhow::Result<Held> {
    use sqlx::ConnectOptions;
    let mut conn = state
        .db()
        .connect_options()
        .connect()
        .await
        .context("failed to open the plugin lifecycle lock's connection")?;
    for plugin in plugins {
        let name = format!("trovato.plugin_lifecycle.{plugin}");
        crate::db::wait_for_advisory_lock(&mut conn, &name)
            .await
            .context("failed to take the plugin lifecycle lock")?;
    }
    Ok(Held(conn))
}

/// Run `action` holding the lifecycle lock of each of `plugins`, taken in
/// name order so two callers never wait on each other.
async fn locked<T, E, F>(state: &AppState, plugins: &[&str], action: F) -> Result<T, E>
where
    F: std::future::Future<Output = Result<T, E>>,
    E: From<anyhow::Error>,
{
    let mut names: Vec<&str> = plugins.to_vec();
    names.sort_unstable();
    names.dedup();
    let held = hold(state, &names).await?;
    let result = action.await;
    held.release().await;
    result
}

fn implements(plugin: &CompiledPlugin, tap: &str) -> bool {
    plugin.info.taps.implements.iter().any(|t| t == tap)
}

/// The places a network wide enable or disable of `plugin` calls its tap,
/// were its site policy `policy`: outside `host` mode the one site; in `host`
/// mode the network host when it runs the plugin and every site that runs
/// it, as [`site_plugins`] decides. Only a [`SitePolicy::Required`] plugin,
/// which runs on every site, lists the sites.
async fn places_under(
    state: &AppState,
    plugin: &str,
    policy: SitePolicy,
) -> anyhow::Result<Vec<Where>> {
    if !host_mode(state) {
        return Ok(vec![None]);
    }
    let mut places = Vec::new();
    if site_plugins::network_host_runs_under(plugin, policy) {
        places.push(Some(site_scope(DEFAULT_TENANT_ID)));
    }
    let sites: Vec<Uuid> = match policy {
        SitePolicy::NetworkOnly => Vec::new(),
        SitePolicy::Required => {
            sqlx::query_scalar("SELECT id FROM tenant WHERE id <> $1 ORDER BY id")
                .bind(DEFAULT_TENANT_ID)
                .fetch_all(state.db())
                .await
                .context("failed to list the sites")?
        }
        SitePolicy::SiteChoice | SitePolicy::OperatorAssigned => {
            site_plugins::sites_running_under(plugin, policy)
        }
    };
    places.extend(
        sites
            .into_iter()
            .filter(|site| *site != DEFAULT_TENANT_ID)
            .map(|site| Some(site_scope(site))),
    );
    Ok(places)
}

/// [`places_under`] the policy `plugin` has now.
async fn network_places(state: &AppState, plugin: &str) -> anyhow::Result<Vec<Where>> {
    places_under(state, plugin, site_plugins::policy_of(plugin)).await
}

/// `plugin`'s manifest and directory, from the plugins directories. One that
/// is there and refused is an error saying why, never taken for missing.
async fn find_on_disk(
    state: &AppState,
    plugin: &str,
) -> Result<Option<(PluginInfo, PathBuf)>, LifecycleError> {
    let mut discovery = discovery::discover(state.plugin_path()).await;
    if let Some(refusal) = discovery.refusal(plugin) {
        return Err(LifecycleError::Refused(refusal.error.clone()));
    }
    Ok(discovery.found.remove(plugin))
}

/// `plugin` compiled: the one this server loaded at boot, or compiled now
/// from `dir` (its directory, when found) with the server's engine.
async fn compiled_from(
    state: &AppState,
    plugin: &str,
    dir: Option<&std::path::Path>,
) -> Result<Arc<CompiledPlugin>, LifecycleError> {
    if let Some(loaded) = state.plugin_runtime().get_plugin(plugin) {
        return Ok(loaded);
    }
    let dir = dir.ok_or_else(|| LifecycleError::NotFound(plugin.to_string()))?;
    let compiled = state.plugin_runtime().compile_detached(plugin, dir).await?;
    if !compiled.info.item_tap_kinds.is_empty() {
        let kinds = crate::content::kind::all_names(state.db()).await?;
        compiled.info.check_item_tap_kinds(&kinds)?;
    }
    Ok(compiled)
}

/// [`compiled_from`], finding the plugin's directory first.
async fn compiled(state: &AppState, plugin: &str) -> Result<Arc<CompiledPlugin>, LifecycleError> {
    if let Some(loaded) = state.plugin_runtime().get_plugin(plugin) {
        return Ok(loaded);
    }
    let found = find_on_disk(state, plugin).await?;
    compiled_from(state, plugin, found.as_ref().map(|(_, dir)| dir.as_path())).await
}

/// Call `tap` on `plugin` in `place`, with the services every tap gets and
/// no user.
async fn call(
    state: &AppState,
    plugin: &Arc<CompiledPlugin>,
    tap: &str,
    place: Where,
) -> LifecycleCall {
    let request = RequestState::new(UserContext::anonymous(), state.tap_services().clone());
    let run = state.tap_dispatcher().call_lifecycle(plugin, tap, request);
    match place {
        Some(scope) => tenant_scope::scope(scope, run).await,
        None => run.await,
    }
}

/// Call `tap_disable` on each of `places`, collecting each failure as a
/// warning.
async fn disable_taps(
    state: &AppState,
    plugin: &Arc<CompiledPlugin>,
    places: &[Where],
) -> Vec<String> {
    let mut warnings = Vec::new();
    for place in places {
        if let Some(reason) = call(state, plugin, "tap_disable", *place).await.failure() {
            warnings.push(on(*place, reason));
        }
    }
    warnings
}

/// Call `tap_enable` on each of `places` in order. On the first failure,
/// `tap_disable` runs on the places already enabled, and the failure's reason
/// is returned.
async fn enable_taps(
    state: &AppState,
    plugin: &Arc<CompiledPlugin>,
    places: &[Where],
) -> Result<(), String> {
    for (done, place) in places.iter().enumerate() {
        if let Some(reason) = call(state, plugin, "tap_enable", *place).await.failure() {
            let reason = on(*place, reason);
            let undo = disable_taps(state, plugin, &places[..done]).await;
            for warning in undo {
                tracing::warn!(plugin = %plugin.info.name, %warning, "tap_disable failed undoing an enable");
            }
            return Err(reason);
        }
    }
    Ok(())
}

/// Enable `plugin` network wide. Refused, with nothing changed, when it is
/// not installed, its API version is not this kernel's, or a dependency is
/// not enabled. Its pending migrations run, its status becomes enabled,
/// `tap_install` runs if it never has, then `tap_enable` runs on every site
/// it now runs on. When `tap_enable` fails, or anything after the status was
/// stored does, the status goes back to disabled; a failed tap's reason is
/// [`LifecycleError::EnableFailed`].
///
/// Enabling an enabled plugin changes nothing and calls nothing.
///
/// It runs to its end on a task of its own even when the caller goes away, as a
/// request does whose browser disconnects: dropped between two steps, it would
/// leave a migration cut short, an index half built among them.
pub async fn enable(state: &AppState, plugin: &str) -> Result<Outcome, LifecycleError> {
    let (state, plugin) = (state.clone(), plugin.to_string());
    let scope = tenant_scope::current();
    let actor = crate::services::audit::AuditActor::current();
    let run = async move { locked(&state, &[plugin.as_str()], enable_held(&state, &plugin)).await };
    purged_if_changed(
        tokio::spawn(tenant_scope::within(scope, actor.scope(run)))
            .await
            .context("the enable did not finish")?,
    )
}

/// A plugin enabled, disabled or uninstalled network wide changes what every
/// page of every site may render (B644): purge them all once it is stored.
fn purged_if_changed(result: Result<Outcome, LifecycleError>) -> Result<Outcome, LifecycleError> {
    if result.as_ref().is_ok_and(|outcome| outcome.changed) {
        crate::edge_cache::purge_everything_in(crate::edge_cache::PurgeScope::Network);
    }
    result
}

async fn enable_held(state: &AppState, plugin: &str) -> Result<Outcome, LifecycleError> {
    let pool = state.db();
    if !status::is_installed(pool, plugin).await? {
        return Err(LifecycleError::NotInstalled(plugin.to_string()));
    }
    if !status::is_disabled(pool, plugin).await? {
        return Ok(Outcome::default());
    }
    // An installed plugin whose files this process cannot see (another
    // search path, files not deployed yet) is enabled as before the taps were
    // called: nothing can be called, and a start that finds no files for it
    // skips it. The warning says so.
    let Some((info, dir)) = find_on_disk(state, plugin).await? else {
        if !status::set_status(pool, plugin, status::STATUS_ENABLED).await? {
            return Err(LifecycleError::NotInstalled(plugin.to_string()));
        }
        return Ok(Outcome {
            changed: true,
            warnings: vec![not_found_warning(plugin)],
        });
    };
    info.check_api_compatibility()
        .map_err(|e| LifecycleError::Refused(format!("{e:#}")))?;
    let enabled = status::get_enabled_names(pool).await?;
    if let Some(dependency) = info.dependencies.iter().find(|d| !enabled.contains(d)) {
        return Err(LifecycleError::Refused(format!(
            "Cannot enable {plugin}: it depends on {dependency}, which is not enabled."
        )));
    }
    let compiled = compiled_from(state, plugin, Some(&dir)).await?;

    // The tables its taps write exist before any of them runs, as at boot.
    if !info.migrations.files.is_empty() {
        migration::run_plugin_migrations(pool, plugin, &info, &dir).await?;
        crate::host::sql_functions::learn(pool)
            .await
            .context("could not read the database's functions")?;
        // The other servers read them again too.
        crate::cache::generation::bump(crate::cache::generation::CacheKind::SitePlugins);
    }
    if !status::set_status(pool, plugin, status::STATUS_ENABLED).await? {
        return Err(LifecycleError::NotInstalled(plugin.to_string()));
    }
    // The next start may find its files gone or broken.
    let guards = [(plugin, super::field_guards::guards(&compiled))].into();
    if let Err(e) = status::record_guards(pool, &guards).await {
        // The server that starts next stores it, or does not start.
        tracing::warn!(plugin, error = %e, "whether the plugin guards fields was not stored");
    }
    // From here every failure puts the status back: nothing leaves a plugin
    // stored enabled whose tap_enable did not run.
    let finished = async {
        // A first enable: claimed here, so no starting server runs it again.
        if status::claim_tap_install(pool, plugin).await? {
            let place = host_mode(state).then(|| site_scope(DEFAULT_TENANT_ID));
            if let Some(reason) = call(state, &compiled, "tap_install", place).await.failure() {
                tracing::warn!(plugin, %reason, "tap_install failed on a first enable");
            }
        }
        if !implements(&compiled, "tap_enable") {
            return Ok(());
        }
        let places = network_places(state, plugin).await?;
        enable_taps(state, &compiled, &places)
            .await
            .map_err(|reason| LifecycleError::EnableFailed {
                plugin: plugin.to_string(),
                reason,
            })
    }
    .await;
    if let Err(e) = finished {
        if let Err(undo) = status::set_status(pool, plugin, status::STATUS_DISABLED).await {
            tracing::error!(plugin, error = %undo, "failed to put back a plugin whose enable failed");
        }
        return Err(e);
    }
    // An uninstall since this server started freed them.
    if let Err(e) = permission_registry::store_again(pool, state.plugin_permissions(), plugin).await
    {
        tracing::error!(
            plugin,
            error = format!("{e:#}"),
            "failed to store the enabled plugin's permissions; the next start does"
        );
    }
    Ok(Outcome {
        changed: true,
        warnings: Vec::new(),
    })
}

/// The first enable of `plugin` by a starting server (a plugin found on disk
/// and enabled by default, whose `tap_install` that server just ran):
/// `tap_enable` runs on every site it runs on, as on every other enable. A
/// failure stores it disabled and stops it on this server at once (its
/// routes, menus and tools; its other taps stop at the next start, as for a
/// plugin disabled from the admin).
pub async fn enable_at_start(state: &AppState, plugin: &str) {
    let result: Result<(), LifecycleError> = locked(state, &[plugin], async {
        let Some(compiled) = state.plugin_runtime().get_plugin(plugin) else {
            return Ok(());
        };
        if !implements(&compiled, "tap_enable") {
            return Ok(());
        }
        let places = network_places(state, plugin).await?;
        if let Err(reason) = enable_taps(state, &compiled, &places).await {
            tracing::warn!(
                plugin,
                %reason,
                "tap_enable failed on a first enable at start; the plugin is disabled"
            );
            state.set_plugin_enabled(plugin, false);
            status::set_status(state.db(), plugin, status::STATUS_DISABLED).await?;
        }
        Ok(())
    })
    .await;
    if let Err(e) = result {
        tracing::error!(plugin, error = %e, "the first enable at start failed");
    }
}

/// Disable `plugin` network wide: refused while it fills a provider slot;
/// otherwise `tap_disable` runs on every site it runs on, then its status
/// becomes disabled whatever the taps said. Disabling a disabled plugin
/// changes nothing and calls nothing.
pub async fn disable(state: &AppState, plugin: &str) -> Result<Outcome, LifecycleError> {
    purged_if_changed(locked(state, &[plugin], disable_held(state, plugin)).await)
}

async fn disable_held(state: &AppState, plugin: &str) -> Result<Outcome, LifecycleError> {
    let pool = state.db();
    if !status::is_installed(pool, plugin).await? {
        return Err(LifecycleError::NotInstalled(plugin.to_string()));
    }
    if let Some(refusal) = state.slots().disable_refusal(plugin) {
        return Err(LifecycleError::Refused(refusal));
    }
    if status::is_disabled(pool, plugin).await? {
        return Ok(Outcome::default());
    }
    // A plugin whose files are gone cannot be called; it is still disabled.
    let warnings = match compiled(state, plugin).await {
        Ok(compiled) if implements(&compiled, "tap_disable") => {
            let places = network_places(state, plugin).await?;
            disable_taps(state, &compiled, &places).await
        }
        Ok(_) => Vec::new(),
        Err(e) => vec![format!("it was not called: {e}")],
    };
    status::set_status(pool, plugin, status::STATUS_DISABLED).await?;
    Ok(Outcome {
        changed: true,
        warnings,
    })
}

/// Uninstall `plugin`: refused while it is enabled, and refused before
/// anything runs when the tables its applied migrations created cannot be
/// known (its files are gone, a migration file cannot be read or is no
/// longer in its manifest). `tap_uninstall` runs once, then, in one
/// transaction, the tables its applied migrations created are dropped
/// (never one a kernel migration or another plugin's migrations create, and
/// never with `CASCADE`: a table something else depends on fails the
/// uninstall), its applied migrations are forgotten and its `tap_install`
/// marked not run. It stays installed and disabled, as a plugin installed
/// and never enabled: no start enables it again, and its next enable sets
/// it up afresh. A plugin with nothing set up (never enabled since it was
/// installed, or uninstalled already) changes nothing and calls nothing.
/// Its files stay where they are.
pub async fn uninstall(state: &AppState, plugin: &str) -> Result<Outcome, LifecycleError> {
    purged_if_changed(locked(state, &[plugin], uninstall_held(state, plugin)).await)
}

async fn uninstall_held(state: &AppState, plugin: &str) -> Result<Outcome, LifecycleError> {
    let pool = state.db();
    let has_permissions = permission_registry::has_any(pool, plugin).await?;
    if !status::is_installed(pool, plugin).await? {
        // Its status row is gone (a config import may delete it) and it still
        // owns permissions roles hold: take those, there is nothing else.
        if has_permissions {
            return take_permissions(state, plugin).await;
        }
        return Err(LifecycleError::NotInstalled(plugin.to_string()));
    }
    if !status::is_disabled(pool, plugin).await? {
        return Err(LifecycleError::Refused(format!(
            "{plugin} is enabled: disable it before uninstalling it."
        )));
    }
    let applied = {
        let mut conn = pool
            .acquire()
            .await
            .context("failed to read the plugin's migrations")?;
        migration::get_applied_migrations(&mut conn, plugin).await?
    };
    if applied.is_empty() && !status::tap_install_called(pool, plugin).await? {
        if has_permissions {
            return take_permissions(state, plugin).await;
        }
        return Ok(Outcome::default());
    }
    let discovery = discovery::discover(state.plugin_path()).await;
    let found = discovery.to_uninstall(plugin);
    // Its name is not surely its own (two directories hold it, or it is another
    // plugin's), so neither its code nor its tables are touched.
    if found.is_none()
        && let Some(refusal) = discovery.refusal(plugin)
    {
        return Err(LifecycleError::Refused(refusal.error.clone()));
    }
    let tables = owned_tables(plugin, found, discovery.manifests(), &applied).await?;

    let mut warnings = Vec::new();
    match compiled_from(state, plugin, found.map(|(_, dir)| dir.as_path())).await {
        Ok(compiled) => {
            let place = host_mode(state).then(|| site_scope(DEFAULT_TENANT_ID));
            if let Some(reason) = call(state, &compiled, "tap_uninstall", place)
                .await
                .failure()
            {
                warnings.push(reason.to_string());
            }
        }
        Err(e) => warnings.push(format!("it was not called: {e}")),
    }
    let kernel = permission_registry::MadeByKernel::read(pool).await?;
    let mut tx = pool
        .begin()
        .await
        .context("failed to start the uninstall")?;
    for table in &tables {
        let drop = Table::drop()
            .table(Alias::new(table))
            .if_exists()
            .to_string(PostgresQueryBuilder);
        sqlx::query(AssertSqlSafe(drop))
            .execute(&mut *tx)
            .await
            .with_context(|| format!("failed to drop {table}"))?;
    }
    // After the drops, which may wait for a reader: a starting server waits for
    // the lock this takes.
    let revoked =
        permission_registry::take_from_roles(&mut tx, &kernel, state.audit_trail(), plugin).await?;
    sqlx::query("DELETE FROM plugin_migration WHERE plugin = $1")
        .bind(plugin)
        .execute(&mut *tx)
        .await
        .context("failed to forget the plugin's migrations")?;
    sqlx::query(
        "UPDATE plugin_status SET tap_install_called = FALSE, updated_at = $1 WHERE name = $2",
    )
    .bind(chrono::Utc::now().timestamp())
    .bind(plugin)
    .execute(&mut *tx)
    .await
    .context("failed to reset the plugin's status")?;
    tx.commit()
        .await
        .context("failed to commit the uninstall")?;
    state.roles().revoked(&revoked).await;
    if !tables.is_empty() {
        crate::host::table_shape::forget_all();
    }
    tracing::info!(plugin, tables = ?tables, "plugin uninstalled");
    Ok(Outcome {
        changed: true,
        warnings,
    })
}

/// Uninstall a plugin that has nothing left but its permissions.
async fn take_permissions(state: &AppState, plugin: &str) -> Result<Outcome, LifecycleError> {
    let kernel = permission_registry::MadeByKernel::read(state.db()).await?;
    let mut tx = state
        .db()
        .begin()
        .await
        .context("failed to start the uninstall")?;
    let revoked =
        permission_registry::take_from_roles(&mut tx, &kernel, state.audit_trail(), plugin).await?;
    tx.commit()
        .await
        .context("failed to commit the uninstall")?;
    state.roles().revoked(&revoked).await;
    tracing::info!(plugin, "the uninstalled plugin's permissions were freed");
    Ok(Outcome {
        changed: true,
        warnings: Vec::new(),
    })
}

/// The tables `sql` creates, by their folded (lower case) names.
fn created_tables(sql: &str) -> Vec<String> {
    super::db_policy::extract_created_tables(&super::kernel_tables::without_comments(sql))
        .into_iter()
        .map(|table| table.to_lowercase())
        .collect()
}

/// The tables `plugin`'s applied migrations created and it alone owns, in
/// the order to drop them. Refused when they cannot be known.
async fn owned_tables(
    plugin: &str,
    found: Option<&(PluginInfo, PathBuf)>,
    manifests: &[(PluginInfo, PathBuf)],
    applied: &[String],
) -> Result<Vec<String>, LifecycleError> {
    if applied.is_empty() {
        return Ok(Vec::new());
    }
    let refuse = |why: String| {
        LifecycleError::Refused(format!(
            "{plugin} was not uninstalled: {why}, so the tables its migrations created are not known."
        ))
    };
    let Some((info, dir)) = found else {
        return Err(refuse(
            "its files are not on the plugin search path (put them back to uninstall it)"
                .to_string(),
        ));
    };
    if let Some(unknown) = applied.iter().find(|a| !info.migrations.files.contains(a)) {
        return Err(refuse(format!(
            "its applied migration {unknown} is no longer in its manifest"
        )));
    }
    let mut created = Vec::new();
    for file in info.migrations.files.iter().filter(|f| applied.contains(f)) {
        let sql = tokio::fs::read_to_string(dir.join(file))
            .await
            .map_err(|e| refuse(format!("its migration {file} cannot be read ({e})")))?;
        created.extend(created_tables(&sql));
    }
    let mut others = HashSet::new();
    for (other, other_dir) in manifests {
        if other.name == plugin {
            continue;
        }
        for file in &other.migrations.files {
            if let Ok(sql) = tokio::fs::read_to_string(other_dir.join(file)).await {
                others.extend(created_tables(&sql));
            }
        }
    }
    Ok(select_owned(
        created,
        super::kernel_tables::kernel_tables(),
        &others,
    ))
}

/// Of `created` (in creation order), the tables neither the kernel nor
/// another plugin creates, each once, last created first: a later table may
/// reference an earlier one.
fn select_owned(
    created: Vec<String>,
    kernel: &BTreeSet<String>,
    others: &HashSet<String>,
) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut tables: Vec<String> = created
        .into_iter()
        .filter(|table| !kernel.contains(table) && !others.contains(table))
        .filter(|table| seen.insert(table.clone()))
        .collect();
    tables.reverse();
    tables
}

/// Whether `plugin` is enabled network wide, as stored.
async fn network_enabled(state: &AppState, plugin: &str) -> anyhow::Result<bool> {
    Ok(status::is_installed(state.db(), plugin).await?
        && !status::is_disabled(state.db(), plugin).await?)
}

/// Run `tap_enable` on the site `site` after a switch made `plugin` run
/// there, when it is enabled network wide. A plugin whose files this process
/// cannot see stays switched on, uncalled, with a warning, as [`enable`]
/// leaves one. Any error is the caller's to undo the switch for.
async fn after_site_enable(
    state: &AppState,
    plugin: &str,
    site: Uuid,
) -> Result<Vec<String>, LifecycleError> {
    if !network_enabled(state, plugin).await? {
        return Ok(Vec::new());
    }
    let compiled = match compiled(state, plugin).await {
        Ok(compiled) => compiled,
        Err(LifecycleError::NotFound(_)) => return Ok(vec![not_found_warning(plugin)]),
        Err(e) => return Err(e),
    };
    if let Err(reason) = enable_taps(state, &compiled, &[Some(site_scope(site))]).await {
        return Err(LifecycleError::EnableFailed {
            plugin: plugin.to_string(),
            reason,
        });
    }
    Ok(Vec::new())
}

/// Run `tap_disable` on the site `site` before `plugin` is switched off
/// there, when it runs there now.
async fn before_site_disable(state: &AppState, plugin: &str, site: Uuid) -> Vec<String> {
    let runs = match network_enabled(state, plugin).await {
        Ok(enabled) => enabled && site_runs(site, plugin),
        Err(e) => return vec![format!("it was not called: {e}")],
    };
    if !runs {
        return Vec::new();
    }
    match compiled(state, plugin).await {
        Ok(compiled) => disable_taps(state, &compiled, &[Some(site_scope(site))]).await,
        // A site's own members read this: the server's directories, which the
        // reason names, are for the operator.
        Err(LifecycleError::Refused(reason)) => {
            tracing::warn!(plugin, %reason, "tap_disable was not called on a site");
            vec!["it was not called: the plugin did not load on this server".to_string()]
        }
        Err(e) => vec![format!("it was not called: {e}")],
    }
}

/// Whether `site` runs `plugin` (its network wide status aside).
fn site_runs(site: Uuid, plugin: &str) -> bool {
    if site == DEFAULT_TENANT_ID {
        site_plugins::network_host_runs_under(plugin, site_plugins::policy_of(plugin))
    } else {
        site_plugins::active_on(site, plugin)
    }
}

/// The operator enables `plugin` on the site `machine_name`
/// ([`site_plugins::enable_for_site`], `menus` and `skips` as it takes them),
/// then `tap_enable` runs on that site alone when the plugin did not run
/// there before (a switch that only changes who enabled it calls nothing).
/// Any failure after the switch was stored switches it off there again; a
/// failed tap is [`LifecycleError::EnableFailed`].
pub async fn enable_on_site(
    state: &AppState,
    machine_name: &str,
    plugin: &str,
    menus: &[crate::menu::MenuDefinition],
    skips: &crate::routes::live::PluginRouteSkips,
) -> Result<Outcome, LifecycleError> {
    locked(state, &[plugin], async {
        let site = site_id(state, machine_name).await?;
        let ran = site_runs(site, plugin);
        let changed =
            site_plugins::enable_for_site(state.db(), machine_name, plugin, menus, skips).await?;
        let mut warnings = Vec::new();
        if changed && !ran {
            match after_site_enable(state, plugin, site).await {
                Ok(found) => warnings = found,
                Err(e) => {
                    if let Err(undo) =
                        site_plugins::set_for_site(state.db(), machine_name, plugin, false).await
                    {
                        tracing::error!(plugin, site = machine_name, error = %undo, "failed to switch back a plugin whose enable failed");
                    }
                    return Err(e);
                }
            }
        }
        Ok(Outcome { changed, warnings })
    })
    .await
}

/// The operator disables `plugin` on the site `machine_name`: `tap_disable`
/// runs on that site alone when the plugin runs there, then
/// [`site_plugins::set_for_site`] switches it off whatever the tap said.
pub async fn disable_on_site(
    state: &AppState,
    machine_name: &str,
    plugin: &str,
) -> Result<Outcome, LifecycleError> {
    locked(state, &[plugin], async {
        let site = site_id(state, machine_name).await?;
        // Refused switches (a required plugin) are refused before any tap runs.
        let warnings = match site_plugins::policy_of(plugin) {
            SitePolicy::SiteChoice | SitePolicy::OperatorAssigned => {
                before_site_disable(state, plugin, site).await
            }
            _ => Vec::new(),
        };
        let changed = site_plugins::set_for_site(state.db(), machine_name, plugin, false).await?;
        Ok(Outcome { changed, warnings })
    })
    .await
}

/// A site's own role switches `plugin` on the current request's site
/// ([`site_plugins::set_by_member`], which decides who may), with
/// `tap_enable` after a switch that makes it run on that site and
/// `tap_disable` before one that stops it there. Any failure after an
/// enable was stored switches it off again; a failed tap is returned as the
/// reason, `Err(Ok(reason))`; a refusal is `Err(Err(_))`.
pub async fn switch_by_member(
    state: &AppState,
    user: &UserContext,
    installed: &std::collections::HashSet<String>,
    plugin: &str,
    enabled: bool,
) -> Result<Outcome, Result<String, MemberRefusal>> {
    let held = hold(state, &[plugin]).await.map_err(|e| {
        tracing::error!(plugin, error = %e, "failed to take a plugin lifecycle lock");
        Err(MemberRefusal::Failed)
    })?;
    let result = switch_by_member_held(state, user, installed, plugin, enabled).await;
    held.release().await;
    result
}

async fn switch_by_member_held(
    state: &AppState,
    user: &UserContext,
    installed: &std::collections::HashSet<String>,
    plugin: &str,
    enabled: bool,
) -> Result<Outcome, Result<String, MemberRefusal>> {
    let site = tenant_scope::site_host_tenant().ok_or(Err(MemberRefusal::NotOnASite))?;
    let pool = state.db();
    if enabled {
        let ran = site_runs(site, plugin);
        let changed = site_plugins::set_by_member(pool, user, installed, plugin, true)
            .await
            .map_err(Err)?;
        let mut warnings = Vec::new();
        if changed && !ran {
            match after_site_enable(state, plugin, site).await {
                Ok(found) => warnings = found,
                Err(e) => {
                    if let Err(undo) =
                        site_plugins::set_by_member(pool, user, installed, plugin, false).await
                    {
                        tracing::error!(plugin, error = %undo, "failed to switch back a plugin whose enable failed");
                    }
                    return match e {
                        LifecycleError::EnableFailed { reason, .. } => Err(Ok(reason)),
                        e => {
                            tracing::error!(plugin, error = %e, "tap_enable on a site failed");
                            Err(Err(MemberRefusal::Failed))
                        }
                    };
                }
            }
        }
        return Ok(Outcome { changed, warnings });
    }
    // Only a switch the member may make calls the plugin: the same checks
    // `set_by_member` makes again under its lock.
    let may = user.can(site_plugins::ADMINISTER_SITE_PLUGINS)
        && installed.contains(plugin)
        && site_plugins::policy_of(plugin) == SitePolicy::SiteChoice;
    let warnings = if may {
        before_site_disable(state, plugin, site).await
    } else {
        Vec::new()
    };
    let changed = site_plugins::set_by_member(pool, user, installed, plugin, false)
        .await
        .map_err(Err)?;
    Ok(Outcome { changed, warnings })
}

/// What a policy change does to where one plugin runs.
struct Shift {
    plugin: Arc<CompiledPlugin>,
    /// The places that stop running it: `tap_disable` before the change.
    lost: Vec<Where>,
    /// The places that start running it: `tap_enable` after the change.
    gained: Vec<Where>,
}

/// Where `change` stops and starts `change.plugin` running, for a plugin
/// enabled network wide in `host` mode with a tap to call; `None` otherwise.
async fn shift_of(
    state: &AppState,
    change: &PolicyChange,
    warnings: &mut Vec<String>,
) -> anyhow::Result<Option<Shift>> {
    if !host_mode(state) || !network_enabled(state, &change.plugin).await? {
        return Ok(None);
    }
    let plugin = match compiled(state, &change.plugin).await {
        Ok(plugin) => plugin,
        Err(LifecycleError::NotFound(_)) => {
            warnings.push(not_found_warning(&change.plugin));
            return Ok(None);
        }
        Err(e) => {
            warnings.push(format!("{}: it was not called: {e}", change.plugin));
            return Ok(None);
        }
    };
    if !implements(&plugin, "tap_enable") && !implements(&plugin, "tap_disable") {
        return Ok(None);
    }
    let now = places_under(state, &change.plugin, change.was).await?;
    let after = places_under(state, &change.plugin, change.policy).await?;
    let lost: Vec<Where> = now.iter().filter(|p| !after.contains(p)).copied().collect();
    let gained: Vec<Where> = after.iter().filter(|p| !now.contains(p)).copied().collect();
    Ok(Some(Shift {
        plugin,
        lost,
        gained,
    }))
}

/// Store `changes` with [`site_plugins::set_policies`] (all or none, refused
/// when one was changed since it was read), calling each plugin's
/// `tap_disable` on the sites a change stops it running on before the store,
/// and `tap_enable` on those it starts running on after. A failed
/// `tap_disable` does not stop the change; a failed `tap_enable` is a
/// warning too, since the policy is the operator's to set: the plugin runs
/// there, and the warning says it was not set up. Refused changes call
/// `tap_enable` again where `tap_disable` ran. Returns how many policies
/// changed and the warnings.
pub async fn set_policies(
    state: &AppState,
    changes: &[PolicyChange],
) -> anyhow::Result<(usize, Vec<String>)> {
    let names: Vec<&str> = changes.iter().map(|c| c.plugin.as_str()).collect();
    locked(state, &names, async {
        let mut warnings = Vec::new();
        let mut shifts = Vec::new();
        for change in changes {
            if change.was == change.policy {
                continue;
            }
            if let Some(shift) = shift_of(state, change, &mut warnings).await? {
                shifts.push(shift);
            }
        }
        for shift in &shifts {
            for warning in disable_taps(state, &shift.plugin, &shift.lost).await {
                warnings.push(format!("{}'s tap_disable failed: {warning}", shift.plugin.info.name));
            }
        }
        let changed = match site_plugins::set_policies(state.db(), changes).await {
            Ok(changed) => changed,
            Err(e) => {
                for shift in &shifts {
                    if let Err(reason) = enable_taps(state, &shift.plugin, &shift.lost).await {
                        tracing::warn!(plugin = %shift.plugin.info.name, %reason, "tap_enable failed after a refused policy change");
                    }
                }
                return Err(e);
            }
        };
        for shift in &shifts {
            for place in &shift.gained {
                if let Some(reason) = call(state, &shift.plugin, "tap_enable", *place)
                    .await
                    .failure()
                {
                    warnings.push(format!(
                        "{}'s tap_enable failed: {}",
                        shift.plugin.info.name,
                        on(*place, reason)
                    ));
                }
            }
        }
        Ok((changed, warnings))
    })
    .await
}

/// [`set_policies`] for one plugin, whatever its policy was
/// (`trovato plugin policy`). Returns whether the policy changed and the
/// warnings.
pub async fn set_policy(
    state: &AppState,
    plugin: &str,
    policy: SitePolicy,
) -> anyhow::Result<(bool, Vec<String>)> {
    let was = site_plugins::stored_policy(state.db(), plugin).await?;
    let change = PolicyChange {
        plugin: plugin.to_string(),
        was,
        policy,
    };
    let (changed, warnings) = set_policies(state, std::slice::from_ref(&change)).await?;
    Ok((changed > 0, warnings))
}

async fn site_id(state: &AppState, machine_name: &str) -> Result<Uuid, LifecycleError> {
    Ok(
        crate::models::tenant::Tenant::find_by_machine_name(state.db(), machine_name)
            .await?
            .ok_or_else(|| LifecycleError::Refused(format!("no such site: {machine_name}")))?
            .id,
    )
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn a_failure_off_the_network_host_names_its_site() {
        let site = Uuid::now_v7();
        assert_eq!(on(None, "no"), "no");
        assert_eq!(on(Some(site_scope(DEFAULT_TENANT_ID)), "no"), "no");
        assert_eq!(
            on(Some(site_scope(site)), "no"),
            format!("on site {site}: no")
        );
    }

    #[test]
    fn the_default_tenant_is_the_network_host() {
        assert!(site_scope(DEFAULT_TENANT_ID).network_host);
        assert!(!site_scope(Uuid::now_v7()).network_host);
    }

    #[test]
    fn owned_tables_drop_in_reverse_and_never_the_kernels_or_another_plugins() {
        let created = created_tables(
            "-- CREATE TABLE in_a_comment (id int);\n\
             CREATE TABLE IF NOT EXISTS A_First (id int);\n\
             /* CREATE TABLE in_a_block (id int); */\n\
             CREATE TABLE b_second (a int REFERENCES a_first(id));\n\
             CREATE TABLE IF NOT EXISTS item (id int);\n\
             CREATE TABLE shared_one (id int);\n\
             CREATE TABLE a_first (id int);",
        );
        let others: HashSet<String> = ["shared_one".to_string()].into();
        assert_eq!(
            select_owned(
                created,
                crate::plugin::kernel_tables::kernel_tables(),
                &others
            ),
            vec!["b_second", "a_first"]
        );
    }

    #[test]
    fn the_kernel_tables_include_its_own_and_its_ledger() {
        for table in [
            "item",
            "users",
            "category_tag",
            "plugin_status",
            "_sqlx_migrations",
        ] {
            assert!(
                crate::plugin::kernel_tables::is_kernel_table(table),
                "{table}"
            );
        }
        // A plugin's own table, even one the db policy protects.
        assert!(!crate::plugin::kernel_tables::is_kernel_table("webhook"));
    }
}
