//! Finding the plugins on the plugin search path, and refusing the ones whose
//! name is not theirs to have (B366).
//!
//! Every reader of `PLUGINS_DIR` comes through [`discover`]: a starting server,
//! the command line, the admin pages, migrations, configuration and an
//! uninstall. So a plugin refused here has no part anywhere, and the reason
//! is the same wherever it is shown.
//!
//! The rules, in the order they are applied to each directory that holds a
//! manifest:
//!
//! 1. The directory's name, the manifest's file name and the `name` in it are
//!    one name. The name on the disk is the one the file system stores, so a
//!    difference in case counts everywhere.
//! 2. That name is one a plugin may have ([`names::refusal`]).
//! 3. A name held by two directories loads from neither, unless
//!    `PLUGIN_OVERRIDES` lists it; then the later directory on the path wins.
//!    A directory holds the name its manifest says, also when rule 1 refuses
//!    it: the plugin stored its data under that name.
//! 4. A name of a bundled plugin ([`names::is_bundled_only`]) loads from the
//!    bundled directory only, unless `PLUGIN_OVERRIDES` lists it.
//!
//! The bundled directory is the first one `PLUGINS_DIR` lists, whether or not
//! it exists. A link counts where it is, not where it points: putting one in
//! the bundled directory is an operator's act.

use std::collections::{BTreeMap, HashMap};
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use tracing::{info, warn};

use super::PluginInfo;
use super::names;

/// The plugins found, by name, each with its manifest and its directory.
pub type Found = HashMap<String, (PluginInfo, PathBuf)>;

/// Where plugins are looked for: `PLUGINS_DIR` and `PLUGIN_OVERRIDES`.
///
/// A list of directories converts into one with no overrides, the stricter
/// reading.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PluginPath {
    /// The directories, in order. The first is the bundled one.
    pub dirs: Vec<PathBuf>,
    /// The names an operator lets a directory other than the bundled one
    /// provide, also in place of another copy.
    pub overrides: Vec<String>,
}

impl PluginPath {
    /// The search path `dirs` with `overrides` allowed.
    pub fn new(dirs: Vec<PathBuf>, overrides: Vec<String>) -> Self {
        Self { dirs, overrides }
    }

    /// The directories, as an error message names them.
    pub fn describe(&self) -> String {
        listed(&self.dirs)
    }

    fn allows(&self, name: &str) -> bool {
        self.overrides.iter().any(|o| o == name)
    }
}

impl From<&PluginPath> for PluginPath {
    fn from(path: &PluginPath) -> Self {
        path.clone()
    }
}

impl From<&[PathBuf]> for PluginPath {
    fn from(dirs: &[PathBuf]) -> Self {
        Self::new(dirs.to_vec(), Vec::new())
    }
}

impl From<&Vec<PathBuf>> for PluginPath {
    fn from(dirs: &Vec<PathBuf>) -> Self {
        dirs.as_slice().into()
    }
}

impl<const N: usize> From<&[PathBuf; N]> for PluginPath {
    fn from(dirs: &[PathBuf; N]) -> Self {
        dirs.as_slice().into()
    }
}

/// A plugin that was found and does not load, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refusal {
    /// The name in its manifest, or its directory's when that cannot be read.
    pub plugin: String,
    /// Its directory, or each directory that holds the name.
    pub paths: Vec<PathBuf>,
    /// Why, naming the plugin, each path and what to do.
    pub error: String,
    /// Whether it was refused for its name; otherwise its manifest cannot be
    /// used.
    pub for_name: bool,
}

/// What a search of the path found.
#[derive(Debug, Default)]
pub struct Discovery {
    /// The plugins that may load.
    pub found: Found,
    /// The ones refused, by path.
    pub refused: Vec<Refusal>,
    /// Refused plugins whose name is still theirs alone, by that name: an
    /// administrator can uninstall one, although it does not load.
    removable: Found,
    /// Every manifest that could be read, refused ones included.
    manifests: Vec<(PluginInfo, PathBuf)>,
}

impl Discovery {
    /// `plugin`'s manifest and directory, or why it cannot be used.
    ///
    /// # Errors
    ///
    /// When it was refused, with the reason, or is not on `path`.
    pub fn get(&self, plugin: &str, path: &PluginPath) -> anyhow::Result<&(PluginInfo, PathBuf)> {
        if let Some(found) = self.found.get(plugin) {
            return Ok(found);
        }
        match self.refusal(plugin) {
            Some(refusal) => anyhow::bail!("{}", refusal.error),
            None => anyhow::bail!("plugin '{plugin}' not found in {}", path.describe()),
        }
    }

    /// Why `plugin` does not load, when it was found and refused: of several
    /// reasons, the one that covers the most directories.
    pub fn refusal(&self, plugin: &str) -> Option<&Refusal> {
        if self.found.contains_key(plugin) {
            return None;
        }
        self.refused
            .iter()
            .rev()
            .filter(|r| r.plugin == plugin)
            .max_by_key(|r| r.paths.len())
    }

    /// `plugin`'s manifest and directory for an uninstall: also when it does
    /// not load, as long as nothing else can be meant by its name.
    pub(crate) fn to_uninstall(&self, plugin: &str) -> Option<&(PluginInfo, PathBuf)> {
        self.found
            .get(plugin)
            .or_else(|| self.removable.get(plugin))
    }

    /// Every manifest on the path, refused ones included: what an uninstall
    /// asks before it drops a table another plugin may have made.
    pub(crate) fn manifests(&self) -> &[(PluginInfo, PathBuf)] {
        &self.manifests
    }

    /// Log each refusal.
    pub fn log(&self) {
        for refusal in &self.refused {
            warn!(plugin = %refusal.plugin, error = %refusal.error, "plugin refused, skipping");
        }
    }
}

/// A directory holding a manifest, on its way through the rules.
struct Candidate {
    /// Its place on the path.
    position: usize,
    dir: PathBuf,
    /// Its manifest, as an uninstall reads it; `None` when it cannot be read.
    manifest: Option<PluginInfo>,
    /// Its manifest, as a start reads it; `None` when the directory was
    /// already refused and only holds the name.
    parsed: Option<anyhow::Result<PluginInfo>>,
}

/// Search `path` for plugins, reading manifests and compiling nothing.
///
/// A directory that cannot be read is skipped with a warning, so an optional
/// one is safe to leave on the path.
pub async fn discover(path: &PluginPath) -> Discovery {
    let path = path.clone();
    match tokio::task::spawn_blocking(move || discover_blocking(&path)).await {
        Ok(discovery) => discovery,
        Err(e) => {
            tracing::error!(error = %e, "the search for plugins failed");
            Discovery::default()
        }
    }
}

/// [`discover`], for a caller that may block.
pub fn discover_blocking(path: &PluginPath) -> Discovery {
    let mut out = Discovery::default();
    let mut by_name: BTreeMap<String, Vec<Candidate>> = BTreeMap::new();
    // Each entry already seen, by its name and the directory it really is: one
    // directory listed twice, or linked from another, is one plugin.
    let mut seen: Vec<(OsString, PathBuf)> = Vec::new();

    for (position, root) in path.dirs.iter().enumerate() {
        for (entry, dir) in plugin_dirs(root) {
            let manifests = match manifests_in(&dir) {
                Ok(manifests) => manifests,
                Err(e) => {
                    warn!(dir = %dir.display(), error = %e, "failed to read plugin dir");
                    continue;
                }
            };
            if manifests.is_empty() {
                warn!(dir = %dir.display(), "no .info.toml file found, skipping");
                continue;
            }
            let real = dir.canonicalize().unwrap_or_else(|_| dir.clone());
            let key = (entry.clone(), real);
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);

            let entry_name = entry.to_string_lossy().into_owned();
            let [manifest] = manifests.as_slice() else {
                for info in manifests
                    .iter()
                    .filter_map(|file| PluginInfo::parse_to_uninstall(file).ok())
                {
                    out.manifests.push((info, dir.clone()));
                }
                by_name
                    .entry(entry_name.clone())
                    .or_default()
                    .push(Candidate {
                        position,
                        dir: dir.clone(),
                        manifest: None,
                        parsed: None,
                    });
                out.refused.push(Refusal {
                    for_name: false,
                    error: format!(
                        "plugin '{entry_name}' was not loaded: {} holds more than one .info.toml \
                         file. Keep the one named {entry_name}.info.toml",
                        dir.display()
                    ),
                    plugin: entry_name,
                    paths: vec![dir],
                });
                continue;
            };
            // Read as an uninstall reads it, with a table closed to plugins
            // still in it; judged below as a start judges it.
            let loose = PluginInfo::parse_to_uninstall(manifest);
            if let Ok(info) = &loose {
                out.manifests.push((info.clone(), dir.clone()));
            }
            let declared = loose.as_ref().ok().map(|info| info.name.clone());
            let shown = declared.clone().unwrap_or_else(|| entry_name.clone());

            let wrong_name = one_name(&entry, manifest, declared.as_deref()).err();
            if let Some(why) = wrong_name.or_else(|| names::refusal(&entry_name)) {
                let same = shown == entry_name;
                by_name.entry(shown.clone()).or_default().push(Candidate {
                    position,
                    dir: dir.clone(),
                    manifest: loose.ok().filter(|_| same),
                    parsed: None,
                });
                out.refused.push(Refusal {
                    for_name: true,
                    error: format!(
                        "plugin '{shown}' at {} was not loaded: {why}",
                        dir.display()
                    ),
                    plugin: shown,
                    paths: vec![dir],
                });
                continue;
            }
            by_name.entry(entry_name).or_default().push(Candidate {
                position,
                dir,
                manifest: loose.as_ref().ok().cloned(),
                parsed: Some(loose.and_then(|info| {
                    super::db_policy::refuse_closed_declarations(&info)?;
                    Ok(info)
                })),
            });
        }
    }

    for (name, candidates) in by_name {
        settle(path, name, candidates, &mut out);
    }
    out.refused.sort_by(|a, b| a.paths.cmp(&b.paths));
    out
}

/// Decide which of the directories that hold `name` provides it, if any.
fn settle(path: &PluginPath, name: String, mut candidates: Vec<Candidate>, out: &mut Discovery) {
    if names::refusal(&name).is_some() {
        // Each was refused already. When only the shape is wrong and one
        // directory holds the name, it was still this plugin's.
        if let [candidate] = candidates.as_mut_slice()
            && !names::is_reserved(&name)
            && let Some(info) = candidate.manifest.take()
        {
            out.removable.insert(name, (info, candidate.dir.clone()));
        }
        return;
    }
    let allowed = path.allows(&name);
    let dirs: Vec<PathBuf> = candidates.iter().map(|c| c.dir.clone()).collect();
    if let [first, .., last] = dirs.as_slice() {
        if !allowed {
            out.refused.push(Refusal {
                error: format!(
                    "plugin '{name}' was not loaded: more than one directory holds a plugin of \
                     that name: {}. Remove or rename all but one, or add '{name}' to \
                     PLUGIN_OVERRIDES to load the last one",
                    listed(&dirs)
                ),
                plugin: name,
                paths: dirs,
                for_name: true,
            });
            return;
        }
        warn!(
            plugin = %name,
            shadowed = %first.display(),
            used = %last.display(),
            "PLUGIN_OVERRIDES lists a plugin found in more than one plugins directory; \
             the later directory on the search path wins"
        );
    }

    // The last that can be read provides the name; one that cannot is said,
    // and one refused above was.
    candidates.retain(|candidate| candidate.parsed.is_some());
    while let Some(candidate) = candidates.pop() {
        let dir = candidate.dir;
        let Some(parsed) = candidate.parsed else {
            continue;
        };
        if !allowed && candidate.position > 0 && names::is_bundled_only(&name) {
            let bundled = path.dirs.first().map(|d| d.display().to_string());
            out.refused.push(Refusal {
                error: format!(
                    "plugin '{name}' at {} was not loaded: '{name}' is a name for a plugin that \
                     ships with Trovato, which loads only from the first directory of PLUGINS_DIR \
                     ({}). Give the plugin another name, or add '{name}' to PLUGIN_OVERRIDES if \
                     this one is meant to load",
                    dir.display(),
                    bundled.unwrap_or_default(),
                ),
                plugin: name,
                paths: vec![dir],
                for_name: true,
            });
            return;
        }
        match parsed {
            Ok(info) => {
                out.found.insert(name, (info, dir));
                return;
            }
            Err(e) => {
                let instead = candidates.last().map_or_else(String::new, |next| {
                    format!(" ({} is tried instead)", next.dir.display())
                });
                out.refused.push(Refusal {
                    plugin: name.clone(),
                    error: format!(
                        "plugin '{name}' at {} was not loaded{instead}: {e:#}",
                        dir.display()
                    ),
                    paths: vec![dir.clone()],
                    for_name: false,
                });
                if dirs.len() == 1
                    && let Some(info) = candidate.manifest
                {
                    out.removable.insert(name.clone(), (info, dir));
                }
            }
        }
    }
}

/// `Err(why)` unless a plugin's directory `entry`, its `manifest` file and the
/// name `declared` in it (`None` when it cannot be read) are one name.
fn one_name(
    entry: &std::ffi::OsStr,
    manifest: &Path,
    declared: Option<&str>,
) -> Result<(), String> {
    let file = manifest
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_default();
    let stem = file.strip_suffix(".info.toml").unwrap_or(&file);
    if entry.to_str() == Some(stem) && declared.is_none_or(|name| name == stem) {
        return Ok(());
    }
    let inside = declared.map_or_else(String::new, |name| {
        format!(" and the name in it is '{name}'")
    });
    let name = declared.unwrap_or(stem);
    Err(format!(
        "its directory is '{}', its manifest is '{file}'{inside}. The three must be one name: \
         call the directory '{name}' and the manifest '{name}.info.toml'",
        entry.to_string_lossy()
    ))
}

/// The directories in `root`, links to directories included, by name. The
/// name is the one the file system stores.
fn plugin_dirs(root: &Path) -> Vec<(OsString, PathBuf)> {
    if !root.exists() {
        info!(plugins_dir = ?root, "plugins directory does not exist, nothing to discover");
        return Vec::new();
    }
    let entries = match std::fs::read_dir(root) {
        Ok(entries) => entries,
        Err(e) => {
            warn!(plugins_dir = ?root, error = %e, "failed to read plugins directory");
            return Vec::new();
        }
    };
    let mut dirs: Vec<(OsString, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter(|entry| entry.path().is_dir())
        .map(|entry| (entry.file_name(), entry.path()))
        .collect();
    dirs.sort();
    dirs
}

/// The `.info.toml` files in `dir`.
pub(super) fn manifests_in(dir: &Path) -> std::io::Result<Vec<PathBuf>> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.ends_with(".info.toml"))
        })
        .collect();
    files.sort();
    Ok(files)
}

fn listed(dirs: &[PathBuf]) -> String {
    dirs.iter()
        .map(|dir| dir.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
}

/// Each entry of `PLUGIN_OVERRIDES` that does nothing, with why: a name no
/// plugin may have, or one nothing on the path holds.
pub fn idle_overrides(path: &PluginPath, discovery: &Discovery) -> Vec<String> {
    path.overrides
        .iter()
        .filter_map(|name| {
            if let Some(why) = names::refusal(name) {
                return Some(why);
            }
            let held = discovery.found.contains_key(name)
                || discovery.refused.iter().any(|r| r.plugin == *name);
            (!held).then(|| format!("no plugin called '{name}' is on the plugin search path"))
        })
        .collect()
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    struct Path2 {
        _root: tempfile::TempDir,
        bundled: PathBuf,
        site: PathBuf,
    }

    fn two() -> Path2 {
        let root = tempfile::tempdir().unwrap();
        let (bundled, site) = (root.path().join("bundled"), root.path().join("site"));
        std::fs::create_dir_all(&bundled).unwrap();
        std::fs::create_dir_all(&site).unwrap();
        Path2 {
            _root: root,
            bundled,
            site,
        }
    }

    impl Path2 {
        fn search(&self, overrides: &[&str]) -> (PluginPath, Discovery) {
            let path = PluginPath::new(
                vec![self.bundled.clone(), self.site.clone()],
                overrides.iter().map(|o| (*o).to_string()).collect(),
            );
            let discovery = discover_blocking(&path);
            (path, discovery)
        }
    }

    fn write(root: &Path, name: &str, version: &str, rest: &str) {
        std::fs::create_dir_all(root.join(name)).unwrap();
        std::fs::write(
            root.join(name).join(format!("{name}.info.toml")),
            format!("name = \"{name}\"\ndescription = \"d\"\nversion = \"{version}\"\n{rest}"),
        )
        .unwrap();
    }

    #[test]
    fn an_override_allows_a_name_and_never_a_kernel_name() {
        let d = two();
        for name in ["trovato_blog", "notes"] {
            write(&d.bundled, name, "1.0.0", "");
            write(&d.site, name, "2.0.0", "");
        }
        write(&d.site, "ritrovo_importer", "2.0.0", "");
        write(&d.site, "core", "2.0.0", "");
        let all = ["trovato_blog", "notes", "ritrovo_importer", "core"];
        let (_, found) = d.search(&all);
        for name in &all[..3] {
            assert_eq!(found.found[*name].0.version, "2.0.0", "{name}");
            assert!(found.refusal(name).is_none(), "{name}");
        }
        assert!(found.refusal("core").is_some());

        // An override is for the name it lists alone.
        let (_, found) = d.search(&["notes"]);
        assert!(found.found.contains_key("notes"));
        assert!(found.refusal("trovato_blog").is_some());
    }

    /// As before the setting: a later copy that cannot be read does not take
    /// the plugin away, and is said.
    #[test]
    fn an_overriding_copy_that_cannot_be_read_leaves_the_earlier_one() {
        let d = two();
        write(&d.bundled, "notes", "1.0.0", "");
        write(
            &d.site,
            "notes",
            "2.0.0",
            "[taps]\nimplements = [\"tap_nothing\"]\n",
        );
        let (_, found) = d.search(&["notes"]);
        assert_eq!(found.found["notes"].0.version, "1.0.0");
        assert_eq!(found.refused.len(), 1);
        assert_eq!(found.refused[0].paths, [d.site.join("notes")]);
        assert!(found.refused[0].error.contains("is tried instead"));
        assert!(found.refusal("notes").is_none(), "the plugin does load");
    }

    /// Each refusal names the plugin, where it is and what to do.
    #[test]
    fn a_refusal_says_which_where_and_what_to_do() {
        let d = two();
        write(&d.bundled, "notes", "1.0.0", "");
        write(&d.site, "notes", "2.0.0", "");
        write(&d.site, "trovato_x", "1.0.0", "");
        write(&d.site, "kernel_x", "1.0.0", "");
        write(&d.site, "Bad", "1.0.0", "");
        write(&d.site, "right", "1.0.0", "");
        std::fs::rename(d.site.join("right"), d.site.join("wrong")).unwrap();
        let (_, found) = d.search(&[]);
        assert!(found.found.is_empty());
        for (plugin, dirs, advice) in [
            (
                "notes",
                vec![d.bundled.join("notes"), d.site.join("notes")],
                "PLUGIN_OVERRIDES",
            ),
            (
                "trovato_x",
                vec![d.site.join("trovato_x")],
                "PLUGIN_OVERRIDES",
            ),
            ("kernel_x", vec![d.site.join("kernel_x")], "another name"),
            ("Bad", vec![d.site.join("Bad")], "another name"),
            (
                "right",
                vec![d.site.join("wrong")],
                "call the directory 'right'",
            ),
        ] {
            let refusal = found.refusal(plugin).unwrap_or_else(|| panic!("{plugin}"));
            assert_eq!(refusal.paths, dirs);
            assert!(
                refusal.error.contains(&format!("'{plugin}'")),
                "{}",
                refusal.error
            );
            assert!(refusal.error.contains(advice), "{}", refusal.error);
            for dir in dirs {
                assert!(refusal.error.contains(&dir.display().to_string()));
            }
        }
    }

    /// A plugin whose name is only badly formed, or whose manifest names a
    /// closed table, can still be removed; one whose name may be another's not.
    #[test]
    fn what_an_uninstall_may_take_for_a_plugin() {
        let d = two();
        write(&d.site, "Shouting", "1.0.0", "");
        write(
            &d.site,
            "closed",
            "1.0.0",
            "[capabilities]\nhost_interfaces = [\"db\"]\ndb_tables = [\"item\"]\n",
        );
        write(&d.site, "system", "1.0.0", "");
        write(&d.site, "trovato_x", "1.0.0", "");
        for name in ["twice", "Twice_Bad"] {
            write(&d.bundled, name, "1.0.0", "");
            write(&d.site, name, "1.0.0", "");
        }
        let (_, found) = d.search(&[]);
        assert!(found.found.is_empty());
        for (name, removable) in [
            ("Shouting", true),
            ("closed", true),
            ("system", false),
            ("trovato_x", false),
            ("twice", false),
            ("Twice_Bad", false),
        ] {
            assert_eq!(found.to_uninstall(name).is_some(), removable, "{name}");
        }
        assert_eq!(found.manifests().len(), 8);
    }

    /// A directory refused for another reason still holds its name, so no other
    /// directory takes that name, and what is stored under it, in silence.
    #[test]
    fn a_refused_directory_still_holds_its_name() {
        let d = two();
        write(&d.bundled, "goose", "1.0.0", "");
        std::fs::rename(d.bundled.join("goose"), d.bundled.join("goose-plugin")).unwrap();
        write(&d.bundled, "notes", "1.0.0", "");
        std::fs::write(
            d.bundled.join("notes/old.info.toml"),
            "name = \"old\"\ndescription = \"d\"\nversion = \"1.0.0\"\n",
        )
        .unwrap();
        write(&d.site, "goose", "2.0.0", "");
        write(&d.site, "notes", "2.0.0", "");
        let (_, found) = d.search(&[]);
        assert!(found.found.is_empty(), "{:?}", found.found.keys());
        for (name, first) in [("goose", "goose-plugin"), ("notes", "notes")] {
            let refusal = found.refusal(name).unwrap();
            assert_eq!(refusal.paths, [d.bundled.join(first), d.site.join(name)]);
            assert!(refusal.for_name);
            assert!(found.to_uninstall(name).is_none());
        }
        // What the first directory of `notes` declares still counts when
        // another plugin's tables are dropped.
        assert_eq!(found.manifests().len(), 5);

        let (_, found) = d.search(&["goose", "notes"]);
        assert_eq!(found.found["goose"].0.version, "2.0.0");
        assert_eq!(found.found["notes"].0.version, "2.0.0");
    }

    #[test]
    fn an_override_that_does_nothing_is_said() {
        let d = two();
        write(&d.site, "trovato_x", "1.0.0", "");
        let (path, found) = d.search(&["trovato_x", "kernel", "absent"]);
        let idle = idle_overrides(&path, &found);
        assert_eq!(idle.len(), 2, "{idle:?}");
        assert!(idle[0].contains("'kernel'"));
        assert!(idle[1].contains("'absent'"));
    }
}
