//! The enabled plugins that may guard fields and did not load (B663).
//!
//! A plugin guards fields by answering `tap_field_access`. The taps are
//! registered from the plugins that loaded, so one that did not load casts no
//! vote, which reads as "every field is visible". A server therefore notes at
//! startup each enabled plugin that did not load and may implement the tap,
//! and while one of them runs in the current scope the field decision
//! (`content::ItemService::field_access_decisions_for`) hides every field from
//! everyone but administrators: only the plugin knows which fields it guards.
//!
//! Whether a plugin that did not load implements the tap is answered by its
//! manifest, then by what was stored the last time it loaded
//! (`plugin_status.guards_fields`), and when neither says, it is taken to.
//!
//! The answer is held in memory with the plugins themselves, so it changes as
//! they do: on the next start.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{PoisonError, RwLock};

use sqlx::PgPool;

use super::discovery::{self, Discovery};
use super::runtime::{CompiledPlugin, PluginRuntime};

/// The tap a plugin guards fields with.
pub const TAP: &str = "tap_field_access";

/// What a missing guard does to the site, as the log and the admin page say it.
pub const EFFECT: &str =
    "all fields are hidden from everyone but administrators until this is fixed";

/// An enabled plugin that may guard fields and did not load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingGuard {
    /// The plugin's name.
    pub plugin: String,
    /// Why it did not load. It may name a server path: for the log and for
    /// administrators only.
    pub reason: String,
}

/// The guards that were asked about fields and did not answer, since this server
/// started. Held by its [`PluginRuntime`], so one server's failures are not
/// another's.
#[derive(Default)]
pub(crate) struct Unanswered {
    /// How many times it happened.
    times: AtomicU64,
    /// Which plugins, for the plugin page.
    plugins: RwLock<BTreeSet<String>>,
}

/// Whether a loaded plugin guards fields.
pub(crate) fn guards(plugin: &CompiledPlugin) -> bool {
    lists_tap(&plugin.info)
}

fn lists_tap(info: &super::PluginInfo) -> bool {
    info.taps.implements.iter().any(|tap| tap == TAP)
}

impl PluginRuntime {
    /// Note that `plugins` were asked about fields and did not answer, so the
    /// response being made lacks fields it would have the next time. Why each did
    /// not was logged as its call failed.
    pub(crate) fn note_unanswered(&self, plugins: &[String]) {
        self.unanswered.times.fetch_add(1, Ordering::SeqCst);
        tracing::error!(
            ?plugins,
            "a plugin that guards fields did not answer: every field of this request is hidden \
             from everyone but administrators"
        );
        let silent = &self.unanswered.plugins;
        let known = {
            let silent = silent.read().unwrap_or_else(PoisonError::into_inner);
            plugins.iter().all(|plugin| silent.contains(plugin))
        };
        if !known {
            let mut silent = silent.write().unwrap_or_else(PoisonError::into_inner);
            silent.extend(plugins.iter().cloned());
        }
    }

    /// The plugins that guard fields and, at least once since this server
    /// started, were asked and did not answer, by name.
    pub fn silent_guards(&self) -> Vec<String> {
        let silent = &self.unanswered.plugins;
        let silent = silent.read().unwrap_or_else(PoisonError::into_inner);
        silent.iter().cloned().collect()
    }

    /// The count [`Self::note_unanswered`] raises. A response made while it moved
    /// is not shared: it may hide fields for a failure that has passed.
    pub(crate) fn unanswered(&self) -> u64 {
        self.unanswered.times.load(Ordering::SeqCst)
    }

    /// The enabled plugins that may guard fields and did not load, by name.
    pub fn missing_guards(&self) -> &[MissingGuard] {
        &self.missing_guards
    }

    /// Whether a guard is missing in the current scope: on a site's own host
    /// only one the site runs counts, by the rule its taps follow
    /// ([`crate::tap::TapRegistry::get_handlers`]).
    pub fn guard_missing_here(&self) -> bool {
        if self.missing_guards.is_empty() {
            return false;
        }
        match super::site_plugins::here() {
            None => true,
            Some(here) => self.missing_guards.iter().any(|g| here.runs(&g.plugin)),
        }
    }

    /// Note which plugins of `enabled` did not load and may guard fields, and
    /// log each. Called once, after every refusal that can keep a plugin from
    /// loading. With `record`, what each loaded plugin's manifest says is
    /// stored for a start that cannot read it.
    pub async fn find_missing_guards(
        &mut self,
        discovery: &Discovery,
        enabled: &HashSet<String>,
        pool: &PgPool,
        record: bool,
    ) {
        if record && let Err(e) = self.record_guards(pool).await {
            tracing::warn!(error = %e, "which plugins guard fields was not stored");
        }
        let mut absent: Vec<&String> = enabled
            .iter()
            .filter(|name| !self.plugins().contains_key(*name))
            .collect();
        absent.sort_unstable();
        if absent.is_empty() {
            return;
        }
        // Unreadable is unknown, and unknown counts as a guard.
        let recorded = super::status::guard_records(pool, &absent)
            .await
            .unwrap_or_else(|e| {
                tracing::error!(error = %e, "which plugins guard fields could not be read");
                HashMap::new()
            });
        let missing: Vec<MissingGuard> = absent
            .into_iter()
            .filter(|name| {
                manifest_says(discovery, name)
                    .or_else(|| recorded.get(*name).copied())
                    .unwrap_or(true)
            })
            .map(|name| MissingGuard {
                plugin: name.clone(),
                reason: self
                    .why_not_loaded(name)
                    .unwrap_or("it was not found in the plugin directories")
                    .to_string(),
            })
            .collect();
        for guard in &missing {
            tracing::error!(
                plugin = %guard.plugin,
                reason = %guard.reason,
                "an enabled plugin that guards fields did not load: {EFFECT}"
            );
        }
        self.missing_guards = missing;
    }

    /// Why an enabled plugin did not load, when loading it failed.
    pub fn why_not_loaded(&self, plugin: &str) -> Option<&str> {
        self.load_errors()
            .iter()
            .find(|e| e.plugin == plugin)
            .map(|e| e.error.as_str())
    }

    async fn record_guards(&self, pool: &PgPool) -> anyhow::Result<()> {
        let now: BTreeMap<&str, bool> = self
            .plugins()
            .iter()
            .map(|(name, plugin)| (name.as_str(), guards(plugin)))
            .collect();
        super::status::record_guards(pool, &now).await
    }
}

/// Whether `plugin` guards fields by the manifests on the path: `Some(true)`
/// when any that could be read lists the tap, `Some(false)` when the only one
/// there is does not, `None` when they do not settle it.
fn manifest_says(discovery: &Discovery, plugin: &str) -> Option<bool> {
    let mut readable = discovery
        .manifests()
        .iter()
        .filter(|(info, _)| info.name == plugin);
    let (first, dir) = readable.next()?;
    if lists_tap(first) {
        return Some(true);
    }
    let mut others = 0;
    for (info, _) in readable {
        if lists_tap(info) {
            return Some(true);
        }
        others += 1;
    }
    // One of several, one of them perhaps unreadable, is not the only one.
    let alone = others == 0
        && discovery
            .refused
            .iter()
            .filter(|r| r.plugin == plugin)
            .all(|r| r.paths.iter().all(|path| path == dir))
        && discovery::manifests_in(dir).is_ok_and(|files| files.len() == 1);
    alone.then_some(false)
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use std::path::Path;

    fn write(root: &Path, dir: &str, file: &str, text: &str) {
        std::fs::create_dir_all(root.join(dir)).unwrap();
        std::fs::write(root.join(dir).join(file), text).unwrap();
    }

    fn manifest(name: &str, taps: &str) -> String {
        format!(
            "name = \"{name}\"\ndescription = \"d\"\nversion = \"1.0.0\"\n\
             api_version = \"0.100\"\n[taps]\nimplements = [{taps}]\n"
        )
    }

    fn says(roots: &[&Path], plugin: &str) -> Option<bool> {
        let path = roots
            .iter()
            .map(|p| p.to_path_buf())
            .collect::<Vec<_>>()
            .as_slice()
            .into();
        manifest_says(&discovery::discover_blocking(&path), plugin)
    }

    #[test]
    fn one_servers_unanswered_guards_are_not_anothers() {
        // A small pool: each engine reserves its whole pool of address space.
        let config = super::super::PluginConfig {
            max_instances: 1,
            ..Default::default()
        };
        let one = PluginRuntime::new(&config).unwrap();
        let two = PluginRuntime::new(&config).unwrap();
        one.note_unanswered(&["g".to_string()]);
        one.note_unanswered(&["g".to_string()]);
        assert_eq!(one.unanswered(), 2);
        assert_eq!(one.silent_guards(), ["g"]);
        assert_eq!(two.unanswered(), 0);
        assert!(two.silent_guards().is_empty());
    }

    #[test]
    fn a_manifest_settles_it_only_when_it_is_the_only_one() {
        let (one, two) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (a, b) = (one.path(), two.path());
        let both = [a, b];
        write(
            a,
            "g",
            "g.info.toml",
            &manifest("g", "\"tap_field_access\""),
        );
        write(a, "p", "p.info.toml", &manifest("p", "\"tap_menu\""));
        assert_eq!(says(&both, "g"), Some(true));
        assert_eq!(says(&both, "p"), Some(false), "the control");
        assert_eq!(says(&both, "gone"), None);

        // A second manifest in the directory, one that cannot be read.
        write(a, "p", "other.info.toml", "not [toml");
        assert_eq!(says(&both, "p"), None);
        std::fs::remove_file(a.join("p/other.info.toml")).unwrap();

        // A second directory holding the name.
        write(b, "p", "p.info.toml", &manifest("p", "\"tap_menu\""));
        assert_eq!(says(&both, "p"), None);
        write(
            b,
            "p",
            "p.info.toml",
            &manifest("p", "\"tap_field_access\""),
        );
        assert_eq!(says(&both, "p"), Some(true));
        write(b, "p", "p.info.toml", "not [toml");
        assert_eq!(says(&both, "p"), None);

        // The only one, and it does not parse.
        write(b, "q", "q.info.toml", "not [toml");
        assert_eq!(says(&both, "q"), None);
    }
}
