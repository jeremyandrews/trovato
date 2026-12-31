//! CLI command implementations for plugin management.
//!
//! These commands operate with a minimal context (database pool only),
//! without starting the full server. `plugin list` alone compiles the enabled
//! plugins, to say which do not load.

use std::path::Path;

use anyhow::{Context, Result, bail};
use sqlx::PgPool;

use super::discovery::{self, Discovery, PluginPath};
use super::{lifecycle, migration, names, status};
use crate::state::AppState;

/// Scaffold a new plugin directory under `{workspace_root}/plugins/{name}/`.
///
/// Creates `Cargo.toml`, `{name}.info.toml`, `src/lib.rs`,
/// `migrations/.gitkeep` and `AGENTS.md`, the guide a coding agent reads
/// first (from `plugin_agents.md.tmpl`). Also appends the new crate to the workspace
/// `Cargo.toml` members list.
///
/// Must be run from the repository root (the directory containing the
/// workspace `Cargo.toml`). Any failure after directory creation rolls
/// back the partially-written directory.
///
/// # Errors
///
/// Returns an error if the name is invalid, the directory already exists,
/// `workspace_root` is not a Trovato workspace root, or any file write fails.
pub fn cmd_plugin_new(workspace_root: &Path, name: &str) -> Result<()> {
    // Validate: a name that will load.
    if let Some(why) = names::refusal(name) {
        bail!("invalid plugin name: {why}");
    }

    // Validate: workspace_root looks like a Trovato repository root.
    let workspace_cargo = workspace_root.join("Cargo.toml");
    if !workspace_cargo.exists() {
        bail!(
            "no Cargo.toml found at '{}' — run `trovato plugin new` from the repository root",
            workspace_root.display()
        );
    }
    let workspace_content = std::fs::read_to_string(&workspace_cargo)
        .with_context(|| format!("failed to read {}", workspace_cargo.display()))?;
    if !workspace_content.contains("[workspace]") {
        bail!(
            "'{}' is not a workspace Cargo.toml — run `trovato plugin new` from the repository root",
            workspace_cargo.display()
        );
    }

    let plugin_dir = workspace_root.join("plugins").join(name);
    if plugin_dir.exists() {
        bail!(
            "directory '{}' already exists — delete it first if you want to regenerate",
            plugin_dir.display()
        );
    }

    // Create directory tree then write all files. On any failure, remove the
    // partially-created directory so the user can retry without manual cleanup.
    let src_dir = plugin_dir.join("src");
    let migrations_dir = plugin_dir.join("migrations");
    std::fs::create_dir_all(&src_dir)
        .with_context(|| format!("failed to create {}", src_dir.display()))?;
    std::fs::create_dir_all(&migrations_dir)
        .with_context(|| format!("failed to create {}", migrations_dir.display()))?;

    let result = write_scaffold_files(name, &plugin_dir, &src_dir, &migrations_dir, workspace_root);
    if let Err(e) = result {
        let _ = std::fs::remove_dir_all(&plugin_dir);
        return Err(e);
    }

    println!("Plugin '{name}' scaffolded at plugins/{name}/");
    if names::is_bundled_only(name) {
        println!();
        println!(
            "Note: a plugin with this name loads only from the first directory of PLUGINS_DIR. \
             To ship it from another one, choose a name that does not start with trovato_ or test_."
        );
    }
    println!();
    println!("Next steps:");
    println!("  1. Edit plugins/{name}/src/lib.rs to implement your taps");
    println!("  2. Build: cargo build --target wasm32-wasip1 -p {name} --release");
    println!("  3. Install: trovato plugin install {name}");

    Ok(())
}

/// Write all scaffold files. Extracted so `cmd_plugin_new` can roll back on error.
fn write_scaffold_files(
    name: &str,
    plugin_dir: &Path,
    src_dir: &Path,
    migrations_dir: &Path,
    workspace_root: &Path,
) -> Result<()> {
    // Write Cargo.toml.
    let cargo_toml = format!(
        r#"[package]
name = "{name}"
version = "0.1.0"
edition.workspace = true
license.workspace = true
description = "TODO: describe this plugin"

[lints]
workspace = true

[lib]
crate-type = ["cdylib"]

[dependencies]
trovato-sdk = {{ path = "../../crates/plugin-sdk" }}
serde = {{ workspace = true }}
serde_json = {{ workspace = true }}
"#
    );
    write_file(&plugin_dir.join("Cargo.toml"), &cargo_toml)?;

    // Write {name}.info.toml.
    let info_toml = format!(
        r#"name = "{name}"
description = "TODO: describe this plugin"
version = "0.1.0"
dependencies = []

[taps]
implements = [
    "tap_install",
    "tap_cron",
    "tap_queue_info",
    "tap_queue_worker",
]
weight = 0

[migrations]
files = []
"#
    );
    write_file(&plugin_dir.join(format!("{name}.info.toml")), &info_toml)?;

    // Write src/lib.rs.
    let lib_rs = format!(
        r#"//! {name} plugin for Trovato.
//!
//! TODO: describe what this plugin does.

use trovato_sdk::prelude::*;

/// Called once when the plugin is first enabled.
///
/// Use this to seed initial data, register content types, or create
/// database records your plugin depends on.
#[plugin_tap]
pub fn tap_install() -> serde_json::Value {{
    serde_json::json!({{ "status": "ok" }})
}}

/// Called on every cron cycle (every 60 seconds).
///
/// Use this to fetch external data, check for updates, or push work
/// onto a queue for `tap_queue_worker` to process.
#[plugin_tap]
pub fn tap_cron(_input: CronInput) -> serde_json::Value {{
    serde_json::json!({{ "status": "ok" }})
}}

/// Declares the queues this plugin owns.
///
/// Return JSON describing queue name(s) and max concurrency. The kernel
/// will call `tap_queue_worker` for each job pushed onto these queues.
///
/// Example: `[{{"name": "{name}_import", "concurrency": 4}}]`
#[plugin_tap]
pub fn tap_queue_info() -> serde_json::Value {{
    serde_json::json!([])
}}

/// Processes a single queue job.
///
/// Called by the kernel for each job dequeued from the queues declared
/// in `tap_queue_info`. Parse `input["payload"]` and perform the work.
#[plugin_tap]
pub fn tap_queue_worker(input: serde_json::Value) -> serde_json::Value {{
    let _ = input;
    serde_json::json!({{ "status": "ok" }})
}}
"#
    );
    write_file(&src_dir.join("lib.rs"), &lib_rs)?;

    // Write migrations/.gitkeep.
    write_file(&migrations_dir.join(".gitkeep"), "")?;

    // Write AGENTS.md, the guide a coding agent reads first.
    write_file(&plugin_dir.join("AGENTS.md"), &plugin_agents_md(name))?;

    // Append to workspace Cargo.toml members list.
    append_workspace_member(workspace_root, name)?;

    Ok(())
}

/// The scaffolded plugin's `AGENTS.md`: the template compiled into the
/// binary, filled with the plugin's name and the plugin API it is made for.
/// `agent_guide_test` checks that every name it uses exists.
fn plugin_agents_md(name: &str) -> String {
    let (major, minor) = super::KERNEL_API_VERSION;
    include_str!("plugin_agents.md.tmpl")
        .replace("{{name}}", name)
        .replace("{{api}}", &format!("{major}.{minor}"))
}

/// Write `content` to `path`, creating the file (error if it already exists).
fn write_file(path: &Path, content: &str) -> Result<()> {
    std::fs::write(path, content).with_context(|| format!("failed to write {}", path.display()))
}

/// Append `"plugins/{name}"` to the `[workspace]` `members` array in the
/// root `Cargo.toml`.
///
/// Only modifies the first `members = [` block, not `default-members`.
/// Returns an error (rather than a warning) if the block cannot be located,
/// so that the caller's rollback logic can clean up the partially-written
/// plugin directory.
fn append_workspace_member(workspace_root: &Path, name: &str) -> Result<()> {
    let cargo_path = workspace_root.join("Cargo.toml");
    let content = std::fs::read_to_string(&cargo_path)
        .with_context(|| format!("failed to read {}", cargo_path.display()))?;

    let entry = format!("\"plugins/{name}\"");

    // Skip if already present (idempotent).
    if content.contains(&entry) {
        return Ok(());
    }

    // Locate the `members = [` block. We operate only within this block
    // to avoid accidentally modifying `default-members`.
    let Some(members_start) = content.find("members = [") else {
        bail!(
            "could not locate `members = [` in {}; \
             workspace Cargo.toml may have an unexpected format",
            cargo_path.display()
        );
    };

    // Find the closing `]` of the members block.
    let members_region_start = members_start + "members = [".len();
    let Some(members_close_rel) = content[members_region_start..].find(']') else {
        bail!(
            "could not locate closing `]` of members block in {}",
            cargo_path.display()
        );
    };
    let members_close = members_region_start + members_close_rel;

    // Find the last `"plugins/` entry within the members block only.
    let members_block = &content[members_region_start..members_close];
    let Some(last_plugin_rel) = members_block.rfind("\"plugins/") else {
        bail!(
            "could not locate any plugin entries in members block of {}; \
             add 'plugins/{name}' to [workspace] members manually",
            cargo_path.display()
        );
    };

    // Find end of that line.
    let after_last_plugin = members_region_start + last_plugin_rel;
    let line_end = content[after_last_plugin..]
        .find('\n')
        .map(|i| after_last_plugin + i + 1)
        .unwrap_or(content.len());

    let insertion = format!("    \"plugins/{name}\",\n");
    let mut new_content = content.clone();
    new_content.insert_str(line_end, &insertion);

    std::fs::write(&cargo_path, new_content)
        .with_context(|| format!("failed to update {}", cargo_path.display()))?;

    Ok(())
}

/// List the plugins on `path` and the installed ones, saying of each enabled one
/// that does not load why. It writes nothing, and works on a database the last
/// release left, so it can be run before an upgrade. `loaded` is the enabled
/// plugins as a server loads them, when the caller has them; without it they are
/// loaded here.
///
/// # Errors
///
/// When the stored statuses cannot be read.
pub async fn cmd_plugin_list(
    pool: &PgPool,
    path: &PluginPath,
    loaded: Option<&super::PluginRuntime>,
) -> Result<()> {
    let discovery = discovery::discover(path).await;
    let discovered = &discovery.found;
    let statuses = status::get_all_statuses(pool).await?;
    let status_map: std::collections::HashMap<String, &status::PluginStatus> =
        statuses.iter().map(|s| (s.name.clone(), s)).collect();

    if discovered.is_empty() && statuses.is_empty() && discovery.refused.is_empty() {
        println!("No plugins found.");
        return Ok(());
    }

    let failures = load_failures(pool, &discovery, &statuses, loaded).await;
    let status_of = |ps: &status::PluginStatus| match ps.status {
        status::STATUS_ENABLED if failures.contains_key(&ps.name) => "enabled, failed to load",
        status::STATUS_ENABLED => "enabled",
        _ => "disabled",
    };

    println!(
        "{:<20} {:<12} {:<24} {:<13} {:<10}",
        "PLUGIN", "VERSION", "STATUS", "AUTO-ENABLE", "MIGRATIONS"
    );
    println!("{}", "-".repeat(81));

    // Show all discovered plugins
    for (name, (info, _dir)) in discovered {
        let status_str = match status_map.get(name) {
            Some(s) => status_of(s),
            None => "not installed",
        };

        let auto_enable = if info.default_enabled { "yes" } else { "no" };
        let migration_count = info.migrations.files.len();

        println!(
            "{:<20} {:<12} {:<24} {:<13} {}",
            name, info.version, status_str, auto_enable, migration_count
        );
    }

    // Show installed plugins not on disk
    for ps in &statuses {
        if !discovered.contains_key(&ps.name) {
            let why = if discovery.refusal(&ps.name).is_some() {
                "not loaded, see below"
            } else {
                "not on disk"
            };
            println!(
                "{:<20} {:<12} {:<24} {:<13} ? ({why})",
                ps.name,
                ps.version,
                status_of(ps),
                "?"
            );
        }
    }
    print_refused(&discovery);
    let failed: Vec<_> = failures
        .iter()
        .filter(|(name, _)| discovery.refusal(name).is_none())
        .collect();
    if !failed.is_empty() {
        println!();
        println!("Enabled plugins that fail to load:");
        for (name, why) in failed {
            println!("  {name}: {why}");
        }
    }

    Ok(())
}

/// Why each enabled plugin that does not load does not, by name, as `loaded` has
/// it or by loading them as a server does. It calls none.
async fn load_failures(
    pool: &PgPool,
    discovery: &Discovery,
    statuses: &[status::PluginStatus],
    loaded: Option<&super::PluginRuntime>,
) -> std::collections::BTreeMap<String, String> {
    let enabled: std::collections::HashSet<String> = statuses
        .iter()
        .filter(|s| s.status == status::STATUS_ENABLED)
        .map(|s| s.name.clone())
        .collect();
    let mut failures: std::collections::BTreeMap<String, String> = enabled
        .iter()
        .filter(|name| !discovery.found.contains_key(*name))
        .map(|name| {
            let why = discovery
                .refusal(name)
                .map_or("not on disk", |refusal| refusal.error.as_str());
            (name.clone(), why.to_string())
        })
        .collect();
    let refused = |runtime: &super::PluginRuntime| -> Vec<(String, String)> {
        let errors = runtime.load_errors().iter();
        errors
            .map(|e| (e.plugin.clone(), e.error.clone()))
            .collect()
    };
    if let Some(runtime) = loaded {
        failures.extend(refused(runtime));
        return failures;
    }
    if enabled.is_empty() {
        return failures;
    }
    let loaded = async {
        let mut runtime = super::PluginRuntime::new(&super::PluginConfig::from_env())?;
        runtime.load_discovered(discovery, &enabled).await?;
        runtime.refuse_unknown_item_kinds(pool).await?;
        anyhow::Ok(runtime)
    }
    .await;
    match loaded {
        Ok(runtime) => failures.extend(refused(&runtime)),
        Err(e) => println!("The enabled plugins were not tried, their manifests alone read: {e:#}"),
    }
    failures
}

/// Print why each refused plugin does not load.
fn print_refused(discovery: &Discovery) {
    if discovery.refused.is_empty() {
        return;
    }
    println!();
    println!("Plugins that do not load:");
    for refusal in &discovery.refused {
        println!("  {}", refusal.error);
    }
}

/// Say which plugins on `path` load and which do not, reading manifests alone.
///
/// # Errors
///
/// When one does not load.
pub async fn cmd_plugin_check(path: &PluginPath) -> Result<()> {
    let discovery = discovery::discover(path).await;
    println!("Plugin search path: {}", path.describe());
    if !path.overrides.is_empty() {
        println!("PLUGIN_OVERRIDES: {}", path.overrides.join(", "));
    }
    for why in discovery::idle_overrides(path, &discovery) {
        println!("PLUGIN_OVERRIDES has an entry that does nothing: {why}");
    }
    println!("{} plugin(s) can load.", discovery.found.len());
    print_refused(&discovery);
    if !discovery.refused.is_empty() {
        bail!("{} plugin(s) would not load", discovery.refused.len());
    }
    Ok(())
}

/// Install a plugin: validate dependencies, run migrations, then enable it
/// through [`lifecycle::enable`], which runs `tap_install` and `tap_enable`.
pub async fn cmd_plugin_install(state: &AppState, name: &str) -> Result<()> {
    let pool = state.db();
    let path = state.plugin_path();
    let discovery = discovery::discover(path).await;
    let (info, dir) = discovery.get(name, path)?;

    // Check API version compatibility before any filesystem or DB changes.
    info.check_api_compatibility()?;

    let already_installed = status::is_installed(pool, name).await?;

    // Check dependencies before touching the filesystem — bail here so the
    // plugin directory is not modified on a failed install attempt.
    if !already_installed {
        let installed_names = status::get_enabled_names(pool).await?;
        let installed_set: std::collections::HashSet<String> =
            installed_names.into_iter().collect();

        for dep in &info.dependencies {
            if !installed_set.contains(dep) {
                bail!(
                    "plugin '{name}' depends on '{dep}' which is not installed. \
                     Install '{dep}' first with: trovato plugin install {dep}",
                );
            }
        }

        for dep in &info.migrations.depends_on {
            if !installed_set.contains(dep) {
                bail!(
                    "plugin '{name}' migration depends on '{dep}' which is not installed. \
                     Install '{dep}' first with: trovato plugin install {dep}",
                );
            }
        }
    }

    // Copy the compiled WASM into the plugin directory (always overwrite so
    // reinstalls pick up the latest build).
    // `cargo build --target wasm32-wasip1` outputs to target/wasm32-wasip1/release/;
    // the server expects the file at plugins/{name}/{name}.wasm.
    let wasm_dest = dir.join(format!("{name}.wasm"));
    // Anchor on the directory this plugin was discovered in, walking up past
    // its own directory and the plugins directory that contains it, so an
    // app-supplied plugin looks for build output under its own workspace.
    let workspace_root = dir
        .parent()
        .and_then(|plugins_root| plugins_root.parent())
        .unwrap_or(dir);
    let wasm_src = workspace_root
        .join("target")
        .join("wasm32-wasip1")
        .join("release")
        .join(format!("{name}.wasm"));
    let built = wasm_src.is_file();
    if built {
        std::fs::copy(&wasm_src, &wasm_dest).with_context(|| {
            format!(
                "failed to copy WASM from '{}' to '{}'",
                wasm_src.display(),
                wasm_dest.display()
            )
        })?;
    }
    println!(
        "{}",
        wasm_message(name, built, wasm_dest.is_file(), &wasm_src, &wasm_dest)
    );

    // Run any pending migrations (safe to call whether or not already installed;
    // idempotent via ON CONFLICT DO NOTHING in the migration tracker).
    if !info.migrations.files.is_empty() {
        let applied = migration::run_plugin_migrations(pool, name, info, dir).await?;
        if applied.is_empty() {
            if already_installed {
                println!("Plugin '{name}' is already installed. No pending migrations.");
            } else {
                println!("No pending migrations for '{name}'.");
            }
        } else {
            for m in &applied {
                println!("  applied: {m}");
            }
        }
    } else if already_installed {
        println!("Plugin '{name}' is already installed.");
    }

    let was_disabled = !already_installed || status::is_disabled(pool, name).await?;
    if !already_installed {
        // Stored disabled, then enabled through the one enable path, which
        // calls tap_install and tap_enable.
        status::auto_install_new_plugins(pool, &[(name, info.version.as_str(), false)]).await?;
    }
    status::set_version(pool, name, &info.version).await?;
    lifecycle::enable(state, name).await?;
    if !already_installed {
        println!("Plugin '{}' v{} installed and enabled.", name, info.version);
    } else {
        println!("{}", enable_message(name, &info.version, was_disabled));
    }
    Ok(())
}

/// Run pending migrations for one or all plugins.
pub async fn cmd_plugin_migrate(
    pool: &PgPool,
    path: &PluginPath,
    name: Option<&str>,
) -> Result<()> {
    let discovery = discovery::discover(path).await;

    if let Some(name) = name {
        // Single plugin
        let (info, dir) = discovery.get(name, path)?;

        let applied = migration::run_plugin_migrations(pool, name, info, dir).await?;
        if applied.is_empty() {
            println!("No pending migrations for '{name}'.");
        } else {
            println!("Applied {} migration(s) for '{}':", applied.len(), name);
            for m in &applied {
                println!("  {m}");
            }
        }
    } else {
        // All plugins
        print_refused(&discovery);
        let mut lock = crate::migrate::MigrationLock::acquire(pool).await?;
        lock.set_policy(crate::migrate::Policy::default()).await?;
        let results = crate::migrate::run_plugins(&mut lock, &discovery.found).await?;
        lock.release().await?;
        if results.is_empty() {
            println!("No pending migrations.");
        } else {
            for (plugin, applied) in &results {
                println!("{plugin}:");
                for m in applied {
                    println!("  {m}");
                }
            }
        }
    }

    Ok(())
}

/// Enable a plugin through [`lifecycle::enable`], which calls its
/// `tap_enable` (after `tap_install` on a first enable). A failed
/// `tap_enable` leaves it disabled and is the command's error.
///
/// The running servers keep the plugins they loaded: the change reaches them
/// when they restart.
pub async fn cmd_plugin_enable(state: &AppState, name: &str) -> Result<()> {
    let outcome = lifecycle::enable(state, name).await?;
    print_warnings(name, "tap_enable", &outcome.warnings);
    if outcome.changed {
        println!("Plugin '{name}' enabled.");
        crate::system_log::record_info(
            state.db(),
            "plugin",
            &format!("plugin enabled from the CLI: {name}"),
            &[("plugin", name)],
        )
        .await;
        println!("Note: if the server is running, restart it for CLI changes to take effect.");
    } else {
        println!("Plugin '{name}' is already enabled.");
    }
    Ok(())
}

/// Disable a plugin through [`lifecycle::disable`], which calls its
/// `tap_disable` first; a failed tap is printed and the plugin is disabled
/// anyway.
pub async fn cmd_plugin_disable(
    state: &AppState,
    slots: &crate::slots::SlotChoices,
    name: &str,
) -> Result<()> {
    // A plugin the operator put in a slot cannot be disabled out from under
    // it: `slots` is the operator's setting as this command read it.
    if status::is_installed(state.db(), name).await?
        && let Some(refusal) = slots.disable_refusal(name)
    {
        bail!("{refusal}");
    }
    let outcome = lifecycle::disable(state, name).await?;
    print_warnings(name, "tap_disable", &outcome.warnings);
    if outcome.changed {
        println!("Plugin '{name}' disabled.");
        crate::system_log::record_info(
            state.db(),
            "plugin",
            &format!("plugin disabled from the CLI: {name}"),
            &[("plugin", name)],
        )
        .await;
        println!("Note: if the server is running, restart it for CLI changes to take effect.");
    } else {
        println!("Plugin '{name}' is already disabled.");
    }
    Ok(())
}

/// Disable `name` when the plugins could not be loaded (`why`): the status
/// is stored disabled without calling its tap_disable, so a plugin that stops
/// the plugins loading can still be turned off. Refused for a plugin filling
/// a slot, as [`cmd_plugin_disable`] is.
pub async fn cmd_plugin_disable_unloaded(
    pool: &PgPool,
    slots: &crate::slots::SlotChoices,
    name: &str,
    why: &anyhow::Error,
) -> Result<()> {
    if !status::is_installed(pool, name).await? {
        bail!("plugin '{name}' is not installed.");
    }
    if let Some(refusal) = slots.disable_refusal(name) {
        bail!("{refusal}");
    }
    eprintln!("Warning: {name}'s tap_disable was not called: {why:#}");
    if status::set_status(pool, name, status::STATUS_DISABLED).await? {
        println!("Plugin '{name}' disabled.");
        crate::system_log::record_info(
            pool,
            "plugin",
            &format!("plugin disabled from the CLI without its tap_disable: {name}"),
            &[("plugin", name)],
        )
        .await;
    }
    Ok(())
}

/// Uninstall a disabled plugin through [`lifecycle::uninstall`]: its
/// `tap_uninstall` runs, then the tables its migrations created are dropped
/// and its migrations forgotten; it stays installed and disabled. Refused
/// while it is enabled.
pub async fn cmd_plugin_uninstall(state: &AppState, name: &str) -> Result<()> {
    let outcome = lifecycle::uninstall(state, name).await?;
    print_warnings(name, "tap_uninstall", &outcome.warnings);
    if !outcome.changed {
        println!(
            "Plugin '{name}' has nothing to uninstall: it has not been enabled since it was installed."
        );
        return Ok(());
    }
    println!(
        "Plugin '{name}' uninstalled: its tables are dropped, no role holds its permissions, and \
         it stays installed, disabled. Enabling it sets it up afresh."
    );
    crate::system_log::record_info(
        state.db(),
        "plugin",
        &format!("plugin uninstalled from the CLI: {name}"),
        &[("plugin", name)],
    )
    .await;
    Ok(())
}

/// Print each failed lifecycle tap beside a completed action.
fn print_warnings(name: &str, tap: &str, warnings: &[String]) {
    for warning in warnings {
        eprintln!("Warning: {name}'s {tap} failed: {warning}");
    }
}

/// What `plugin install` says about the plugin's WASM file.
fn wasm_message(name: &str, built: bool, installed: bool, src: &Path, dest: &Path) -> String {
    if built {
        format!("Installed WASM: {}", dest.display())
    } else if installed {
        format!("Using the installed WASM: {}", dest.display())
    } else {
        format!(
            "Warning: WASM not found at '{}'. Build it first with:\n  \
             cargo build --target wasm32-wasip1 -p {name} --release",
            src.display()
        )
    }
}

/// What `plugin install` says once an installed plugin is enabled.
fn enable_message(name: &str, version: &str, was_disabled: bool) -> String {
    if was_disabled {
        format!("Plugin '{name}' v{version} re-enabled.")
    } else {
        format!("Plugin '{name}' v{version} is installed and enabled.")
    }
}

#[cfg(test)]
mod message_tests {
    use super::*;

    #[test]
    fn built_wasm_is_reported_as_installed() {
        let m = wasm_message(
            "p",
            true,
            true,
            Path::new("/s/p.wasm"),
            Path::new("/d/p.wasm"),
        );
        assert_eq!(m, "Installed WASM: /d/p.wasm");
    }

    #[test]
    fn installed_wasm_without_build_output_is_used_without_a_warning() {
        let m = wasm_message(
            "p",
            false,
            true,
            Path::new("/s/p.wasm"),
            Path::new("/d/p.wasm"),
        );
        assert_eq!(m, "Using the installed WASM: /d/p.wasm");
    }

    #[test]
    fn missing_wasm_warns_with_the_build_command() {
        let m = wasm_message(
            "p",
            false,
            false,
            Path::new("/s/p.wasm"),
            Path::new("/d/p.wasm"),
        );
        assert!(m.starts_with("Warning: WASM not found at '/s/p.wasm'"));
        assert!(m.contains("cargo build --target wasm32-wasip1 -p p --release"));
    }

    #[test]
    fn enabled_plugin_is_not_said_to_be_re_enabled() {
        assert_eq!(
            enable_message("p", "1.0", false),
            "Plugin 'p' v1.0 is installed and enabled."
        );
    }

    #[test]
    fn disabled_plugin_is_said_to_be_re_enabled() {
        assert_eq!(
            enable_message("p", "1.0", true),
            "Plugin 'p' v1.0 re-enabled."
        );
    }
}
