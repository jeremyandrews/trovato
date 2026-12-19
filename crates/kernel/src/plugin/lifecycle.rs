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
//!   uninstall completes.
//!
//! The running server keeps the plugins it loaded at boot; a status change
//! still reaches each server's loaded set when it restarts. So a lifecycle
//! tap is called on the plugin compiled for the call when no server has it
//! loaded ([`PluginRuntime::compile_detached`]), with the same services any
//! tap gets ([`AppState::tap_services`]) and no user.
//!
//! Outside `host` mode there is one site, so a network wide enable or disable
//! calls its tap once. In `host` mode it calls it once on the network host
//! when that runs the plugin and once on each site that runs it
//! ([`site_plugins`]); a per site switch calls it on that site alone.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use sea_query::{Alias, PostgresQueryBuilder, Table};
use sqlx::AssertSqlSafe;
use uuid::Uuid;

use super::runtime::PluginRuntime;
use super::site_plugins::{self, MemberRefusal};
use super::{CompiledPlugin, PluginInfo, migration, status};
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

/// The places a network wide enable or disable of `plugin` calls its tap:
/// outside `host` mode the one site; in `host` mode the network host when it
/// runs the plugin and every site that runs it, as [`site_plugins`] decides.
async fn network_places(state: &AppState, plugin: &str) -> anyhow::Result<Vec<Where>> {
    if !host_mode(state) {
        return Ok(vec![None]);
    }
    let mut places = Vec::new();
    let network = site_scope(DEFAULT_TENANT_ID);
    if tenant_scope::scope(network, async { site_plugins::active_here(plugin) }).await {
        places.push(Some(network));
    }
    let sites: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM tenant WHERE id <> $1 ORDER BY id")
        .bind(DEFAULT_TENANT_ID)
        .fetch_all(state.db())
        .await
        .context("failed to list the sites")?;
    places.extend(
        sites
            .into_iter()
            .filter(|site| site_plugins::active_on(*site, plugin))
            .map(|site| Some(site_scope(site))),
    );
    Ok(places)
}

/// `plugin`'s manifest and directory, from the plugins directories.
async fn find_on_disk(state: &AppState, plugin: &str) -> Option<(PluginInfo, PathBuf)> {
    PluginRuntime::discover_plugins(state.plugins_dirs())
        .await
        .remove(plugin)
}

/// `plugin` compiled: the one this server loaded at boot, or compiled now
/// from its directory with the server's engine.
async fn compiled(state: &AppState, plugin: &str) -> Result<Arc<CompiledPlugin>, LifecycleError> {
    if let Some(loaded) = state.plugin_runtime().get_plugin(plugin) {
        return Ok(loaded);
    }
    let (_, dir) = find_on_disk(state, plugin)
        .await
        .ok_or_else(|| LifecycleError::NotFound(plugin.to_string()))?;
    Ok(state.plugin_runtime().compile_detached(&dir).await?)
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
/// it now runs on. When `tap_enable` fails the status goes back to disabled
/// and [`LifecycleError::EnableFailed`] carries the reason.
///
/// Enabling an enabled plugin changes nothing and calls nothing.
pub async fn enable(state: &AppState, plugin: &str) -> Result<Outcome, LifecycleError> {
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
    let Some((info, dir)) = find_on_disk(state, plugin).await else {
        if !status::set_status(pool, plugin, status::STATUS_ENABLED).await? {
            return Err(LifecycleError::NotInstalled(plugin.to_string()));
        }
        return Ok(Outcome {
            changed: true,
            warnings: vec![format!(
                "it was not called: no files for {plugin} are on the plugin search path"
            )],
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
    let compiled = compiled(state, plugin).await?;

    // The tables its taps write exist before any of them runs, as at boot.
    if !info.migrations.files.is_empty() {
        migration::run_plugin_migrations(pool, plugin, &info, &dir).await?;
    }
    if !status::set_status(pool, plugin, status::STATUS_ENABLED).await? {
        return Err(LifecycleError::NotInstalled(plugin.to_string()));
    }
    // A first enable: claimed here, so no starting server runs it again.
    if status::claim_tap_install(pool, plugin).await? {
        let place = (host_mode(state)).then(|| site_scope(DEFAULT_TENANT_ID));
        if let Some(reason) = call(state, &compiled, "tap_install", place).await.failure() {
            tracing::warn!(plugin, %reason, "tap_install failed on a first enable");
        }
    }
    let places = network_places(state, plugin).await?;
    if let Err(reason) = enable_taps(state, &compiled, &places).await {
        status::set_status(pool, plugin, status::STATUS_DISABLED).await?;
        return Err(LifecycleError::EnableFailed {
            plugin: plugin.to_string(),
            reason,
        });
    }
    Ok(Outcome {
        changed: true,
        warnings: Vec::new(),
    })
}

/// Disable `plugin` network wide: refused while it fills a provider slot;
/// otherwise `tap_disable` runs on every site it runs on, then its status
/// becomes disabled whatever the taps said. Disabling a disabled plugin
/// changes nothing and calls nothing.
pub async fn disable(state: &AppState, plugin: &str) -> Result<Outcome, LifecycleError> {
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
        Ok(compiled) => {
            let places = network_places(state, plugin).await?;
            disable_taps(state, &compiled, &places).await
        }
        Err(e) => vec![format!("it was not called: {e}")],
    };
    status::set_status(pool, plugin, status::STATUS_DISABLED).await?;
    Ok(Outcome {
        changed: true,
        warnings,
    })
}

/// Uninstall `plugin`: refused while it is enabled. `tap_uninstall` runs
/// once, then, in one transaction, the tables its migrations created are
/// dropped, its applied migrations forgotten and its `plugin_status` row
/// removed, so the next `trovato plugin install` (or a start that finds it,
/// for a plugin enabled by default) installs it afresh. Its files stay where
/// they are.
pub async fn uninstall(state: &AppState, plugin: &str) -> Result<Outcome, LifecycleError> {
    let pool = state.db();
    if !status::is_installed(pool, plugin).await? {
        return Err(LifecycleError::NotInstalled(plugin.to_string()));
    }
    if !status::is_disabled(pool, plugin).await? {
        return Err(LifecycleError::Refused(format!(
            "{plugin} is enabled: disable it before uninstalling it."
        )));
    }
    let on_disk = find_on_disk(state, plugin).await;
    let mut warnings = Vec::new();
    match compiled(state, plugin).await {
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
    let tables = on_disk
        .map(|(info, dir)| owned_tables(&info, &dir))
        .unwrap_or_default();
    let mut tx = pool
        .begin()
        .await
        .context("failed to start the uninstall")?;
    for table in &tables {
        let drop = Table::drop()
            .table(Alias::new(table))
            .if_exists()
            .cascade()
            .to_string(PostgresQueryBuilder);
        sqlx::query(AssertSqlSafe(drop))
            .execute(&mut *tx)
            .await
            .with_context(|| format!("failed to drop {table}"))?;
    }
    sqlx::query("DELETE FROM plugin_migration WHERE plugin = $1")
        .bind(plugin)
        .execute(&mut *tx)
        .await
        .context("failed to forget the plugin's migrations")?;
    sqlx::query("DELETE FROM plugin_status WHERE name = $1")
        .bind(plugin)
        .execute(&mut *tx)
        .await
        .context("failed to remove the plugin's status")?;
    tx.commit()
        .await
        .context("failed to commit the uninstall")?;
    tracing::info!(plugin, tables = ?tables, "plugin uninstalled");
    Ok(Outcome {
        changed: true,
        warnings,
    })
}

/// The tables `info`'s migrations create, never one the kernel protects.
fn owned_tables(info: &PluginInfo, dir: &std::path::Path) -> Vec<String> {
    let mut tables: Vec<String> = info
        .migrations
        .files
        .iter()
        .filter_map(|file| std::fs::read_to_string(dir.join(file)).ok())
        .flat_map(|sql| super::db_policy::extract_created_tables(&sql))
        .filter(|table| !super::db_policy::is_protected_table(table))
        .collect();
    let mut seen = std::collections::HashSet::new();
    tables.retain(|table| seen.insert(table.clone()));
    // Created last, dropped first: a later table may reference an earlier one.
    tables.reverse();
    tables
}

/// Whether `plugin` is enabled network wide, as stored.
async fn network_enabled(state: &AppState, plugin: &str) -> anyhow::Result<bool> {
    Ok(status::is_installed(state.db(), plugin).await?
        && !status::is_disabled(state.db(), plugin).await?)
}

/// Run `tap_enable` on the site `site` after its switch to `plugin` was
/// stored (`changed`), when the plugin is enabled network wide; on a failure
/// `revert` puts the switch back and the reason is returned. A plugin whose
/// files this process cannot see stays switched on, uncalled, with a warning,
/// as [`enable`] leaves one.
async fn after_site_enable<F, Fut>(
    state: &AppState,
    plugin: &str,
    site: Uuid,
    revert: F,
) -> Result<Vec<String>, LifecycleError>
where
    F: FnOnce() -> Fut,
    Fut: std::future::Future<Output = anyhow::Result<()>>,
{
    if !network_enabled(state, plugin).await? {
        return Ok(Vec::new());
    }
    let compiled = match compiled(state, plugin).await {
        Ok(compiled) => compiled,
        Err(LifecycleError::NotFound(_)) => {
            return Ok(vec![format!(
                "it was not called: no files for {plugin} are on the plugin search path"
            )]);
        }
        Err(e) => return Err(e),
    };
    if let Err(reason) = enable_taps(state, &compiled, &[Some(site_scope(site))]).await {
        revert().await?;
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
        Ok(enabled) => enabled && site_runs(site, plugin).await,
        Err(e) => return vec![format!("it was not called: {e}")],
    };
    if !runs {
        return Vec::new();
    }
    match compiled(state, plugin).await {
        Ok(compiled) => disable_taps(state, &compiled, &[Some(site_scope(site))]).await,
        Err(e) => vec![format!("it was not called: {e}")],
    }
}

/// Whether `site` runs `plugin` (its network wide status aside).
async fn site_runs(site: Uuid, plugin: &str) -> bool {
    tenant_scope::scope(site_scope(site), async {
        site_plugins::active_here(plugin)
    })
    .await
}

/// The operator enables `plugin` on the site `machine_name`
/// ([`site_plugins::enable_for_site`], `menus` and `skips` as it takes them),
/// then `tap_enable` runs on that site alone; a failure switches it off there
/// again and returns [`LifecycleError::EnableFailed`].
pub async fn enable_on_site(
    state: &AppState,
    machine_name: &str,
    plugin: &str,
    menus: &[crate::menu::MenuDefinition],
    skips: &crate::routes::live::PluginRouteSkips,
) -> Result<Outcome, LifecycleError> {
    let site = site_id(state, machine_name).await?;
    let changed =
        site_plugins::enable_for_site(state.db(), machine_name, plugin, menus, skips).await?;
    let mut warnings = Vec::new();
    if changed {
        warnings = after_site_enable(state, plugin, site, || async {
            site_plugins::set_for_site(state.db(), machine_name, plugin, false)
                .await
                .map(|_| ())
        })
        .await?;
    }
    Ok(Outcome { changed, warnings })
}

/// The operator disables `plugin` on the site `machine_name`: `tap_disable`
/// runs on that site alone when the plugin runs there, then
/// [`site_plugins::set_for_site`] switches it off whatever the tap said.
pub async fn disable_on_site(
    state: &AppState,
    machine_name: &str,
    plugin: &str,
) -> Result<Outcome, LifecycleError> {
    let site = site_id(state, machine_name).await?;
    // Refused switches (a required plugin) are refused before any tap runs.
    match site_plugins::policy_of(plugin) {
        site_plugins::SitePolicy::SiteChoice | site_plugins::SitePolicy::OperatorAssigned => {}
        _ => {
            let changed =
                site_plugins::set_for_site(state.db(), machine_name, plugin, false).await?;
            return Ok(Outcome {
                changed,
                warnings: Vec::new(),
            });
        }
    }
    let warnings = before_site_disable(state, plugin, site).await;
    let changed = site_plugins::set_for_site(state.db(), machine_name, plugin, false).await?;
    Ok(Outcome { changed, warnings })
}

/// A site's own role switches `plugin` on the current request's site
/// ([`site_plugins::set_by_member`], which decides who may), with
/// `tap_enable` after an enable on that site and `tap_disable` before a
/// disable there. A failed `tap_enable` switches it off again and is
/// returned as the reason, `Err(Ok(reason))`; a refusal is `Err(Err(_))`.
pub async fn switch_by_member(
    state: &AppState,
    user: &UserContext,
    installed: &std::collections::HashSet<String>,
    plugin: &str,
    enabled: bool,
) -> Result<Outcome, Result<String, MemberRefusal>> {
    let site = tenant_scope::site_host_tenant().ok_or(Err(MemberRefusal::NotOnASite))?;
    let pool = state.db();
    if enabled {
        let changed = site_plugins::set_by_member(pool, user, installed, plugin, true)
            .await
            .map_err(Err)?;
        let mut warnings = Vec::new();
        if changed {
            let revert = || async {
                site_plugins::set_by_member(pool, user, installed, plugin, false)
                    .await
                    .map(|_| ())
                    .map_err(|e| anyhow::anyhow!("{e}"))
            };
            match after_site_enable(state, plugin, site, revert).await {
                Ok(found) => warnings = found,
                Err(LifecycleError::EnableFailed { reason, .. }) => return Err(Ok(reason)),
                Err(e) => {
                    tracing::error!(plugin, error = %e, "tap_enable on a site failed");
                    return Err(Err(MemberRefusal::Failed));
                }
            }
        }
        return Ok(Outcome { changed, warnings });
    }
    // Only a switch the member may make calls the plugin: the same checks
    // `set_by_member` makes again under its lock.
    let may = user.can(site_plugins::ADMINISTER_SITE_PLUGINS)
        && installed.contains(plugin)
        && site_plugins::policy_of(plugin) == site_plugins::SitePolicy::SiteChoice;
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
    fn owned_tables_drop_in_reverse_and_never_a_protected_one() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("001.sql"),
            "CREATE TABLE IF NOT EXISTS a_first (id int);\n\
             CREATE TABLE b_second (a int REFERENCES a_first(id));\n\
             CREATE TABLE users (id int);",
        )
        .unwrap();
        let mut info: PluginInfo = toml::from_str(
            "name = \"p\"\ndescription = \"\"\nversion = \"1\"\n[taps]\nimplements = []\n",
        )
        .unwrap();
        info.migrations.files = vec!["001.sql".to_string()];
        assert_eq!(owned_tables(&info, dir.path()), vec!["b_second", "a_first"]);
    }
}
