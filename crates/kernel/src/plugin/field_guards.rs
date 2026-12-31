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

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};

use sqlx::PgPool;

use super::discovery::{self, Discovery};
use super::runtime::{CompiledPlugin, PluginRuntime};

/// The tap a plugin guards fields with.
pub const TAP: &str = "tap_field_access";

/// What a missing guard does to the site, as the log and the admin page say it.
pub const EFFECT: &str =
    "all fields are hidden from everyone but administrators until this is fixed";

/// Why an enabled plugin with no files did not load.
const NOT_FOUND: &str = "it was not found in the plugin directories";

/// An enabled plugin that may guard fields and did not load.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingGuard {
    /// The plugin's name.
    pub plugin: String,
    /// Why it did not load. It may name a server path: for the log and for
    /// administrators only.
    pub reason: String,
}

/// One request's, or one index read's, asking of the guards.
struct Asked {
    /// One of them did not answer.
    failed: AtomicBool,
    /// After that no field is shown or changed for the rest of it, nor is any
    /// guard asked again.
    closes: bool,
}

tokio::task_local! {
    static ASKED: Arc<Asked>;
}

/// Run `f`, one request, and say whether a guard was asked in it and did not
/// answer. From then on every field is hidden in it.
pub(crate) async fn in_a_request<F: Future>(f: F) -> (F::Output, bool) {
    watch(f, true).await
}

/// Run `f` and say whether a guard was asked in it and did not answer, which
/// hides what was asked about and nothing more.
pub(crate) async fn noting_failures<F: Future>(f: F) -> (F::Output, bool) {
    watch(f, false).await
}

async fn watch<F: Future>(f: F, closes: bool) -> (F::Output, bool) {
    let asked = Arc::new(Asked {
        failed: AtomicBool::new(false),
        closes,
    });
    let output = ASKED.scope(asked.clone(), f).await;
    let failed = asked.failed.load(Ordering::SeqCst);
    // A request made within another is part of its answer.
    if failed {
        note_failure();
    }
    (output, failed)
}

fn note_failure() {
    let _ = ASKED.try_with(|asked| asked.failed.store(true, Ordering::SeqCst));
}

/// Whether a guard did not answer earlier in this request.
pub(crate) fn failed_in_this_request() -> bool {
    ASKED
        .try_with(|asked| asked.closes && asked.failed.load(Ordering::SeqCst))
        .unwrap_or(false)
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
        note_failure();
        tracing::error!(
            ?plugins,
            "a plugin that guards fields did not answer: every field of this request is hidden \
             from everyone but administrators"
        );
        let silent = &self.silent_guards;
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
        let silent = &self.silent_guards;
        let silent = silent.read().unwrap_or_else(PoisonError::into_inner);
        silent.iter().cloned().collect()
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
    ///
    /// # Errors
    ///
    /// When a loaded guard could not be stored as one.
    pub async fn find_missing_guards(
        &mut self,
        discovery: &Discovery,
        enabled: &HashSet<String>,
        pool: &PgPool,
        record: bool,
    ) -> anyhow::Result<()> {
        if record && let Err(e) = self.record_guards(pool).await {
            // A record that says a guard is none would open every field the day
            // its files cannot be read.
            if self.plugins().values().any(|plugin| guards(plugin)) {
                return Err(e.context("which plugins guard fields could not be stored"));
            }
            tracing::warn!(error = %e, "which plugins guard fields was not stored");
        }
        let mut absent: Vec<&String> = enabled
            .iter()
            .filter(|name| !self.plugins().contains_key(*name))
            .collect();
        absent.sort_unstable();
        if absent.is_empty() {
            return Ok(());
        }
        self.not_found = absent
            .iter()
            .filter(|name| !self.load_errors().iter().any(|e| e.plugin == ***name))
            .map(|name| (*name).clone())
            .collect();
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
                reason: self.why_not_loaded(name).unwrap_or(NOT_FOUND).to_string(),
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
        Ok(())
    }

    /// Why a plugin enabled when this server started did not load.
    pub fn why_not_loaded(&self, plugin: &str) -> Option<&str> {
        self.load_errors()
            .iter()
            .find(|e| e.plugin == plugin)
            .map(|e| e.error.as_str())
            .or_else(|| self.not_found.contains(plugin).then_some(NOT_FOUND))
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

    /// What happens in one request is no other's, and a request within another is
    /// part of it.
    #[tokio::test]
    async fn a_failure_closes_its_own_request_alone() {
        let ((), clean) = in_a_request(async {
            let ((), failed) = in_a_request(async { note_failure() }).await;
            assert!(failed && failed_in_this_request());
        })
        .await;
        assert!(clean, "the outer request holds the inner one's answer");
        let (one, two) = tokio::join!(
            in_a_request(async {
                note_failure();
                tokio::task::yield_now().await;
                failed_in_this_request()
            }),
            in_a_request(async {
                tokio::task::yield_now().await;
                failed_in_this_request()
            }),
        );
        assert_eq!((one, two), ((true, true), (false, false)));
        let read = noting_failures(async {
            note_failure();
            failed_in_this_request()
        });
        assert_eq!(read.await, (false, true), "an index read goes on");
        assert!(!failed_in_this_request());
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
