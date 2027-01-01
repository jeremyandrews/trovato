//! What a CI run needs of the Coverage job, the Theme accessibility checks, the
//! Test shards' second pass (B575bv, B575bx), a release image of its own
//! (B575by), the modes of the Admin accessibility checks (B575ce) and the
//! Pagefind Harness job (B575cf).
//!
//! They ran on every pull request, whatever it changed, and took most of a
//! run's job minutes. The `changes` job of `ci.yml` asks this module once, and
//! Coverage, the theme and the admin checks, the image build and the Pagefind
//! Harness read its answers; a Test shard asks it for the second pass itself, so
//! that it need not wait for a runner to take that job
//! (`scripts/ci-test-passes.sh`). Every other job but Build runs as before, and no other event skips anything for what changed.
//!
//! The rules fail in different directions, on purpose:
//!
//! * Coverage runs only when a changed path is one that can break the Coverage
//!   job itself ([`breaks_coverage`]): the tests it runs also run in the Test
//!   shards, on every pull request.
//! * The theme checks are skipped only when every changed path is one proven
//!   unable to reach them ([`cannot_change_a_theme`]). A path nobody listed
//!   runs them, on [`STANDING_THEMES`] and every theme it belongs to; a path
//!   the theme jobs themselves run on ([`checks_every_theme`]) runs them all.
//! * The integration tests run a second time on the same database only when a
//!   path that both passes stand on changes ([`needs_second_pass`]). They run
//!   once on every pull request.
//! * The release `Dockerfile` is built only when a changed path is one the
//!   image build, or the job that tests the image, reads specially
//!   ([`needs_release_image`]), or a changed Rust file names
//!   `debug_assertions`, so its code differs by profile ([`profile_code`],
//!   B575cf). Otherwise the Cluster job tests the kernel and
//!   the plugins the run built anyway, in the same runtime stage: it runs on
//!   every pull request either way, and `main` always builds the real image.
//! * The administration's checks are skipped only when every changed path is
//!   one proven unable to reach them ([`cannot_change_the_administration`],
//!   B575cd). Otherwise they open every page: in all four modes when a changed
//!   path is a stylesheet or one the checks themselves run on
//!   ([`checks_every_mode`]), and else in [`STANDING_MODES`]. A path nobody
//!   listed checks those two.
//! * The Pagefind Harness runs only when a changed path is search code, or one
//!   its job runs on ([`runs_the_harness`]), or when the Flake gate selects one
//!   of its tests ([`selected_harness_test`]). It builds the kernel too, so a
//!   change to anything else there that breaks the harness shows on `main`.
//!
//! The job Build, the kernel compiled for release, asks nothing here: it runs on
//! every push to `main` and every dispatched run, and on no pull request
//! (B575cf). [`release_build`] words that for the summary.
//!
//! What a pull request leaves out runs on `main`. A list of changed files that
//! cannot be read, is empty or is cut short runs everything.

use std::fmt;
use std::path::Path;

use crate::flake_gate::select::{git_command, select, workspace_packages};
use crate::flake_gate::{PAGEFIND_HARNESS, prebuilt_groups};

/// One answer: whether the jobs run, and why, for the job summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// Whether the jobs run.
    pub run: bool,
    /// The reason, a phrase that names the path that decided where one did.
    pub why: String,
}

/// The themes a run checks. Displayed as the `themes` output of the `changes`
/// job: `none`, `all`, or a JSON array of names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Themes {
    /// No theme.
    None,
    /// Every theme under `themes/`.
    All,
    /// These, sorted, each the name of a directory that exists.
    Only(Vec<String>),
}

impl fmt::Display for Themes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("none"),
            Self::All => f.write_str("all"),
            Self::Only(names) => write!(f, "{}", serde_json::Value::from(names.as_slice())),
        }
    }
}

/// The themes' answer, and why, for the job summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThemesAnswer {
    /// The themes the run checks.
    pub themes: Themes,
    /// The reason, as in [`Answer`].
    pub why: String,
}

/// The modes the administration is checked in. Displayed as the `admin_modes`
/// output of the `changes` job: `none`, `all`, or a JSON array of names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Modes {
    /// No mode: the checks are skipped whole.
    None,
    /// Every mode `npm test` runs in `tests/admin-a11y/`.
    All,
    /// These, each a project of `tests/admin-a11y/playwright.config.mjs`.
    Only(Vec<String>),
}

impl fmt::Display for Modes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::None => f.write_str("none"),
            Self::All => f.write_str("all"),
            Self::Only(names) => write!(f, "{}", serde_json::Value::from(names.as_slice())),
        }
    }
}

/// The modes' answer, and why, for the job summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModesAnswer {
    /// The modes the run checks the administration in.
    pub modes: Modes,
    /// The reason, as in [`Answer`].
    pub why: String,
}

/// The answers for one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// Whether the Coverage shards run.
    pub coverage: Answer,
    /// Which themes the Theme accessibility checks run on.
    pub themes: ThemesAnswer,
    /// Whether the Test shards run the integration tests a second time.
    pub second_pass: Answer,
    /// Whether the release image is built, for the Cluster job to test.
    pub release_image: Answer,
    /// Which modes the Admin accessibility checks run in.
    pub admin_modes: ModesAnswer,
    /// Whether the Pagefind Harness job runs.
    pub harness: Answer,
}

/// A theme of the checkout: a directory under `themes/` with a `theme.toml`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Theme {
    /// The directory's name.
    pub name: String,
    /// The theme it is built on, whose templates and styles it also shows.
    pub base: Option<String>,
}

/// The two themes every pull request that could change a theme checks, on two
/// different demo sites. Of the last 600 CI runs before B575bx, 12 pull request
/// runs failed a theme: `trovato_rs` was red in 11 of them and alone in 10,
/// and the twelfth failed all that finished. `pietra`'s demo site has the photographs
/// and comments that `trovato_rs`'s has not. `docs/testing-ci.md`, "What a pull
/// request may skip", has the comparison.
pub const STANDING_THEMES: [&str; 2] = ["pietra", "trovato_rs"];

/// The two modes every pull request that could change the administration checks
/// it in. `light`
/// stays because many specs run in it alone. Until B575ce, six runs of two pull
/// requests failed an accessibility check in `rtl` on a page `light` passed, all
/// from markup or label text; `narrow` had one such run, from a pull request that
/// changed a stylesheet, and `dark` none. `docs/testing-ci.md`, "What a pull
/// request may skip", has the evidence.
/// `scripts/ci-admin-a11y-modes.sh` reads the pair from the line below, and
/// takes no list without both.
pub const STANDING_MODES: [&str; 2] = ["light", "rtl"];

/// Directories whose content the Coverage job itself runs on: the workflows,
/// the CI scripts and their configuration (`docker/postgres/init/` is what
/// `scripts/ci-database-role.sh` applies), these tools, and Cargo's settings.
/// `scripts/` holds the list of plugins the job builds.
const COVERAGE_DIRS: &[&str] = &[
    ".cargo/",
    ".config/",
    ".github/",
    "crates/ci-tools/",
    "docker/postgres/init/",
    "scripts/",
];

/// Files that change how the Coverage job builds, wherever they are.
const COVERAGE_NAMES: &[&str] = &[
    "Cargo.lock",
    "Cargo.toml",
    "build.rs",
    "rust-toolchain.toml",
];

/// Directories proven unable to change the kernel or either kind of site it is
/// checked on, a theme's demo site or the administration's. The evidence for
/// each is in `docs/testing-ci.md`, "What a pull request may skip"; add one only
/// with evidence of the same kind, for both. The administration's checks read
/// one part of `docs/` ([`cannot_change_the_administration`]).
const NO_SITE_DIRS: &[&str] = &[
    "changelog.d/",
    "crates/kernel-test-common/src/",
    "deploy/",
    "docs/",
    "upgrading.d/",
    "verification/",
];

/// Directories the release image's build or the Cluster job reads specially:
/// Cargo's settings, the workflows, and what the compose files mount.
const RELEASE_IMAGE_DIRS: &[&str] = &[".cargo/", ".github/", "docker/"];

/// The scripts the two cluster jobs and the `Dockerfile` run, with the ones
/// those run, and this rule itself. A unit test follows them from `ci.yml` and
/// the `Dockerfile` and fails when one is not here.
const RELEASE_IMAGE_FILES: &[&str] = &[
    "crates/ci-tools/src/bin/ci-changed-jobs.rs",
    "crates/ci-tools/src/changed_jobs.rs",
    "deploy/aws/scripts/restore-drill.sh",
    "deploy/aws/scripts/restore-files.sh",
    "deploy/aws/scripts/restore-site.sh",
    "deploy/aws/scripts/test-restore-drill.sh",
    "scripts/ci-changed-files.sh",
    "scripts/ci-check-image-contents.sh",
    "scripts/ci-cluster-image.sh",
    "scripts/ci-cluster-source.sh",
    "scripts/ci-database-role.sh",
    "scripts/ci-image-plugins.sh",
    "scripts/ci-slow-tests.sh",
    "scripts/ci-start-minio.sh",
    "scripts/ci-time-budgets.sh",
    "scripts/ci-time-limits.sh",
    "scripts/docker-recipe-manifests.pl",
    "scripts/test-compose-database.sh",
    "tests/theme-a11y/scripts/unpack-kernel.sh",
];

/// Files the release image's build reads specially, wherever they are.
const RELEASE_IMAGE_NAMES: &[&str] = &[
    ".dockerignore",
    "Cargo.lock",
    "Cargo.toml",
    "Dockerfile",
    "build.rs",
    "rust-toolchain.toml",
];

/// Whether a change to `path` is one the release image's build, or the job
/// that tests the image, reads specially: the toolchain, the dependencies and
/// profiles, the build itself, the compose files and the scripts. A change to
/// anything else reaches the image only as source the run compiles anyway, or
/// as a file both images copy.
pub fn needs_release_image(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let compose = (name.starts_with("docker-compose") || name.starts_with("compose"))
        && (name.ends_with(".yml") || name.ends_with(".yaml"));
    compose
        || RELEASE_IMAGE_DIRS.iter().any(|dir| path.starts_with(dir))
        || RELEASE_IMAGE_FILES.contains(&path)
        || RELEASE_IMAGE_NAMES.contains(&name)
}

/// Directories whose content the Pagefind Harness job runs on or compares: the
/// harness, the codec it proves, the search settings and queue the index code
/// reads, Cargo's settings, and the tool that lists the job's test binaries for
/// the Flake gate.
const HARNESS_DIRS: &[&str] = &[
    ".cargo/",
    "crates/ci-tools/src/flake_gate/",
    "crates/kernel/src/search/",
    "crates/pagefind-harness/",
    "crates/search-index/",
];

/// Files the job runs on, the kernel's files that fill and build the index
/// (`cron/mod.rs` also names what the harness imports), and the kernel's files
/// they call to choose an item's text, fields and comments and to write a field
/// as text. Unit tests follow all of these, and name what is left out.
const HARNESS_FILES: &[&str] = &[
    ".github/workflows/ci.yml",
    ".rustfmt.toml",
    // It names the Pagefind release, which the harness is pinned to.
    "Dockerfile",
    "clippy.toml",
    "crates/ci-tools/src/bin/ci-changed-jobs.rs",
    "crates/ci-tools/src/bin/flake-gate.rs",
    "crates/ci-tools/src/changed_jobs.rs",
    "crates/kernel/src/content/body_field.rs",
    "crates/kernel/src/content/field_value.rs",
    "crates/kernel/src/content/kind.rs",
    "crates/kernel/src/content/page_meta.rs",
    "crates/kernel/src/cron/mod.rs",
    "crates/kernel/src/cron/pagefind.rs",
    "crates/kernel/src/cron/search_index.rs",
    "crates/kernel/src/cron/search_update.rs",
    "crates/kernel/src/display/format.rs",
    "crates/kernel/src/display/lens.rs",
    "crates/kernel/src/display/looks.rs",
    "crates/kernel/src/display/plan.rs",
    "crates/kernel/src/display/prepare.rs",
    "crates/kernel/src/display/store.rs",
    "crates/kernel/src/display/tree.rs",
    "crates/kernel/src/models/comment.rs",
    "crates/kernel/src/plugin/field_guards.rs",
    "crates/kernel/src/routes/helpers.rs",
    "scripts/ci-pack-prebuilt.sh",
    "scripts/ci-tools-bin.sh",
    "scripts/flake-gate.sh",
];

/// Files that change how the harness builds, wherever they are: it has a lock
/// file of its own, built `--locked`, which a new dependency of any crate under
/// it makes stale.
const HARNESS_NAMES: &[&str] = &[
    "Cargo.lock",
    "Cargo.toml",
    "build.rs",
    "rust-toolchain.toml",
];

/// Whether a change to `path` is one to search code, or to what the Pagefind
/// Harness job runs on.
pub fn runs_the_harness(path: &str) -> bool {
    // The pin alone: only the security audit reads it.
    if path == ".cargo/advisory-db-pin" {
        return false;
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    HARNESS_DIRS.iter().any(|dir| path.starts_with(dir))
        || HARNESS_FILES.contains(&path)
        || HARNESS_NAMES.contains(&name)
}

/// What the theme jobs themselves run on, so that a change to it could break
/// or blind the checks of any theme: a directory with its `/`, or a file.
const EVERY_THEME: &[&str] = &[
    ".github/workflows/ci.yml",
    "crates/ci-tools/src/bin/ci-changed-jobs.rs",
    "crates/ci-tools/src/changed_jobs.rs",
    // What scripts/ci-database-role.sh applies.
    "docker/postgres/init/",
    "scripts/ci-database-role.sh",
    "scripts/ci-theme-a11y-result.sh",
    "scripts/ci-theme-a11y-themes.sh",
    "tests/theme-a11y/",
];

/// What the Admin accessibility jobs themselves run on, so that a change to it
/// could break or blind the checks in any mode: a directory with its `/`, or a
/// file.
const EVERY_MODE: &[&str] = &[
    ".github/workflows/ci.yml",
    "crates/ci-tools/src/bin/ci-changed-jobs.rs",
    "crates/ci-tools/src/changed_jobs.rs",
    // What scripts/ci-database-role.sh applies.
    "docker/postgres/init/",
    "scripts/ci-admin-a11y-modes.sh",
    "scripts/ci-admin-a11y-result.sh",
    "scripts/ci-database-role.sh",
    "tests/admin-a11y/",
    // What these checks share with the theme checks: the dealing of the parts,
    // the times it reads, and what unpacks the kernel.
    "tests/theme-a11y/scripts/costs.json",
    "tests/theme-a11y/scripts/parts.mjs",
    "tests/theme-a11y/scripts/unpack-kernel.sh",
];

/// The endings of a stylesheet's name, in lower case.
const STYLESHEETS: &[&str] = &[".css", ".less", ".sass", ".scss"];

/// Directories that both passes of a Test shard stand on: the shared fixture,
/// and the CI itself.
const SECOND_PASS_DIRS: &[&str] = &[
    ".config/",
    ".github/",
    "crates/ci-tools/",
    "crates/kernel-test-common/",
    "scripts/",
];

/// Whether a change to `path` can break the Coverage job itself, rather than
/// a test, which the Test shards run too.
pub fn breaks_coverage(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    COVERAGE_DIRS.iter().any(|dir| path.starts_with(dir)) || COVERAGE_NAMES.contains(&name)
}

/// Whether a change to `path` is proven unable to change the kernel, a theme's
/// demo site or the administration's, or what checks them, `docs/admin/` aside:
/// what the two lists below share.
fn cannot_change_a_site(path: &str) -> bool {
    if NO_SITE_DIRS.iter().any(|dir| path.starts_with(dir)) {
        return true;
    }
    // The pin alone, not `.cargo/`: only the security audit reads it.
    if path == ".cargo/advisory-db-pin" {
        return true;
    }
    let parts: Vec<&str> = path.split('/').collect();
    match parts.as_slice() {
        // The repository's own Markdown, not a crate's README, which can be
        // compiled in (`#![doc = include_str!(..)]`).
        [file] => file.ends_with(".md"),
        // Integration tests and their fixtures.
        ["crates", _, "tests", _, ..] => true,
        _ => false,
    }
}

/// Whether a change to `path` is proven unable to change a theme's demo site
/// or its checks.
pub fn cannot_change_a_theme(path: &str) -> bool {
    let parts: Vec<&str> = path.split('/').collect();
    // A plugin's Rust code: the theme sites run no compiled plugin. The rest of
    // a plugin's directory (its manifest, templates, stylesheets and
    // migrations) is read by a kernel that finds it on disk.
    cannot_change_a_site(path) || matches!(parts.as_slice(), ["plugins", _, "src", _, ..])
}

/// Whether a change to `path` is proven unable to change the administration or
/// its checks. Not a plugin's Rust code, as for a theme: the site these checks
/// seed installs compiled plugins. And nothing under `docs/admin/`:
/// `tests/admin-a11y/routes.mjs` takes the pages to open from the inventory
/// there, and `aria.spec.mjs` names `screen-reader/`.
pub fn cannot_change_the_administration(path: &str) -> bool {
    cannot_change_a_site(path) && !path.starts_with("docs/admin/")
}

/// Whether a change to `path` could break or blind the checks of every theme.
pub fn checks_every_theme(path: &str) -> bool {
    EVERY_THEME
        .iter()
        .any(|p| path == *p || (p.ends_with('/') && path.starts_with(p)))
}

/// Whether a change to `path` could break the administration in one mode alone,
/// as a stylesheet can, or break or blind its checks in any.
pub fn checks_every_mode(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    STYLESHEETS.iter().any(|end| lower.ends_with(end))
        || EVERY_MODE
            .iter()
            .any(|p| path == *p || (p.ends_with('/') && path.starts_with(p)))
}

/// Whether a change to `path` needs the integration tests run twice on one
/// database, and the guard that the second pass adds no rows.
pub fn needs_second_pass(path: &str) -> bool {
    SECOND_PASS_DIRS.iter().any(|dir| path.starts_with(dir))
}

/// The manifest of the theme in `dir`.
fn manifest_in(dir: &Path) -> Result<toml::Table, String> {
    let file = dir.join("theme.toml");
    std::fs::read_to_string(&file)
        .map_err(|e| e.to_string())
        .and_then(|text| text.parse().map_err(|e: toml::de::Error| e.to_string()))
        .map_err(|e| format!("{}: {e}", file.display()))
}

/// The text a manifest gives `key`.
fn text_of(manifest: &toml::Table, key: &str) -> Option<String> {
    manifest.get(key)?.as_str().map(String::from)
}

/// The themes under `root`, by name.
///
/// # Errors
///
/// When the directory or a manifest cannot be read.
pub fn themes_in(root: &Path) -> Result<Vec<Theme>, String> {
    let mut themes = Vec::new();
    for entry in std::fs::read_dir(root.join("themes")).map_err(|e| format!("themes/: {e}"))? {
        let entry = entry.map_err(|e| format!("themes/: {e}"))?;
        if !entry.path().join("theme.toml").is_file() {
            continue;
        }
        themes.push(Theme {
            name: entry
                .file_name()
                .into_string()
                .map_err(|_| "a theme's name is not UTF-8".to_string())?,
            base: text_of(&manifest_in(&entry.path())?, "base"),
        });
    }
    themes.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(themes)
}

/// The standing themes, every theme `files` changes, and every theme built on
/// one of those, all of them among `themes`. `None` when the checkout's themes
/// are not what the rule expects: a standing one is missing, or a name is not
/// a plain one.
fn themes_for(files: &[String], themes: &[Theme]) -> Option<Vec<String>> {
    let plain = |name: &str| {
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-".contains(c))
    };
    if !themes.iter().all(|t| plain(&t.name))
        || !STANDING_THEMES
            .iter()
            .all(|s| themes.iter().any(|t| t.name == *s))
    {
        return None;
    }
    let changed = |name: &str| {
        files.iter().any(|f| {
            f.strip_prefix("themes/")
                .and_then(|rest| rest.split_once('/'))
                .is_some_and(|(dir, _)| dir == name)
        })
    };
    let mut chosen: Vec<&Theme> = themes.iter().filter(|t| changed(&t.name)).collect();
    // One more generation of children each time, until none is new.
    loop {
        let children: Vec<&Theme> = themes
            .iter()
            .filter(|t| !chosen.contains(t))
            .filter(|t| chosen.iter().any(|c| t.base.as_ref() == Some(&c.name)))
            .collect();
        if children.is_empty() {
            break;
        }
        chosen.extend(children);
    }
    let mut names: Vec<String> = chosen.iter().map(|t| t.name.clone()).collect();
    names.extend(STANDING_THEMES.map(String::from));
    names.sort();
    names.dedup();
    Some(names)
}

/// `path` as the log and the job summary show it. A pull request's author
/// chooses its file names, and one may hold a line break, a workflow command
/// or Markdown, so every character but the plain ones of a path is written as
/// its escape.
fn shown(path: &str) -> String {
    path.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "/._-+@ ".contains(c) {
                c.to_string()
            } else {
                c.escape_unicode().to_string()
            }
        })
        .collect()
}

/// `path` as a reason names it: `shown`, but a path in a directory of `themes/`
/// that is no theme of the checkout (one the change deletes, say) is only
/// `themes/`, so no theme is named that does not exist.
fn named(path: &str, themes: &[Theme]) -> String {
    match path.strip_prefix("themes/") {
        Some(rest)
            if !themes
                .iter()
                .any(|t| rest.split('/').next() == Some(&t.name)) =>
        {
            "themes/".to_string()
        }
        _ => shown(path),
    }
}

/// The themes' answer for a pull request that changes `files`.
fn decide_themes(files: &[String], themes: &[Theme]) -> ThemesAnswer {
    let Some(first) = files.iter().find(|f| !cannot_change_a_theme(f)) else {
        return ThemesAnswer {
            themes: Themes::None,
            why: "every changed file is on the list of paths that cannot change a theme; the \
                  checks run on `main`"
                .to_string(),
        };
    };
    if let Some(f) = files.iter().find(|f| checks_every_theme(f)) {
        return ThemesAnswer {
            themes: Themes::All,
            why: format!("the theme jobs themselves run on `{}`", named(f, themes)),
        };
    }
    match themes_for(files, themes) {
        Some(names) => ThemesAnswer {
            themes: Themes::Only(names),
            why: format!(
                "`{}` is not on the list of paths that cannot change a theme, so the two \
                 standing themes and any the change belongs to are checked; the rest are on main",
                named(first, themes)
            ),
        },
        None => ThemesAnswer {
            themes: Themes::All,
            why: "the themes of this checkout could not be read, or a standing one is missing"
                .to_string(),
        },
    }
}

/// The modes' answer for a pull request that changes `files`.
fn decide_modes(files: &[String], themes: &[Theme]) -> ModesAnswer {
    let Some(first) = files.iter().find(|f| !cannot_change_the_administration(f)) else {
        return ModesAnswer {
            modes: Modes::None,
            why: "every changed file is on the list of paths that cannot change the \
                  administration; the checks run on `main`"
                .to_string(),
        };
    };
    match files.iter().find(|f| checks_every_mode(f)) {
        Some(f) => ModesAnswer {
            modes: Modes::All,
            why: format!(
                "`{}` is a stylesheet or a file these checks run on",
                named(f, themes)
            ),
        },
        None => ModesAnswer {
            modes: Modes::Only(STANDING_MODES.map(String::from).to_vec()),
            why: format!(
                "`{}` is not on the list of paths that cannot change the administration, so \
                 every page is checked; nothing changed is a stylesheet or a file these checks \
                 run on, so the other modes are on main",
                named(first, themes)
            ),
        },
    }
}

/// The answers for a run on `event` that changes `files`, or `Err` with the
/// reason the list could not be read, in a checkout that holds `themes`.
pub fn decide(event: &str, files: Result<&[String], &str>, themes: &[Theme]) -> Decision {
    let everything = |why: String| {
        let answer = Answer {
            run: true,
            why: why.clone(),
        };
        Decision {
            coverage: answer.clone(),
            themes: ThemesAnswer {
                themes: Themes::All,
                why: why.clone(),
            },
            second_pass: answer.clone(),
            release_image: answer,
            admin_modes: ModesAnswer {
                modes: Modes::All,
                why: why.clone(),
            },
            harness: Answer { run: true, why },
        }
    };
    if event != "pull_request" {
        return everything(format!("a {event} run skips nothing for what changed"));
    }
    let files = match files {
        Ok([]) => return everything("the list of changed files is empty".to_string()),
        Ok(files) => files,
        Err(why) => return everything(format!("the changed files could not be read: {why}")),
    };
    let coverage = match files.iter().find(|f| breaks_coverage(f)) {
        Some(f) => Answer {
            run: true,
            why: format!("`{}` can break the Coverage job", named(f, themes)),
        },
        None => Answer {
            run: false,
            why: "nothing changed can break the Coverage job itself; the Test shards run every \
                  test, and Coverage runs on `main`"
                .to_string(),
        },
    };
    let second_pass = match files.iter().find(|f| needs_second_pass(f)) {
        Some(f) => Answer {
            run: true,
            why: format!("both passes stand on `{}`", named(f, themes)),
        },
        None => Answer {
            run: false,
            why: "nothing changed is part of the shared fixture or of the CI; every test runs \
                  once here and twice on `main`"
                .to_string(),
        },
    };
    let release_image = match files.iter().find(|f| needs_release_image(f)) {
        Some(f) => Answer {
            run: true,
            why: format!(
                "the image build or the Cluster job reads `{}` specially",
                named(f, themes)
            ),
        },
        None => Answer {
            run: false,
            why: "nothing changed is read specially by the image build; the Cluster job tests \
                  the kernel and plugins this run built, and `main` builds the release image"
                .to_string(),
        },
    };
    let harness = match files.iter().find(|f| runs_the_harness(f)) {
        Some(f) => Answer {
            run: true,
            why: format!(
                "`{}` is search code or a file the harness's job runs on",
                named(f, themes)
            ),
        },
        None => Answer {
            run: false,
            why: "nothing changed is search code or a file its job runs on; the harness runs \
                  on `main`"
                .to_string(),
        },
    };
    Decision {
        coverage,
        themes: decide_themes(files, themes),
        second_pass,
        release_image,
        admin_modes: decide_modes(files, themes),
        harness,
    }
}

/// How to read what the changed files hold, where their paths alone do not say.
/// Each answers with its first find, nothing, or why it could not be told, and
/// is asked only when the paths left its job out: both read the whole tree.
pub struct Reading<P, H> {
    /// A changed Rust file whose code differs by profile ([`profile_code`]).
    pub profile_code: P,
    /// A harness test the Flake gate selects ([`selected_harness_test`]).
    pub harness_test: H,
}

impl Decision {
    /// The decision once the files were read. Reading only ever adds a job: what
    /// a path asked for stays, with its reason, and what could not be read runs.
    #[must_use]
    pub fn after_reading<P, H>(mut self, reading: Reading<P, H>) -> Self
    where
        P: FnOnce() -> Result<Option<String>, String>,
        H: FnOnce() -> Result<Option<String>, String>,
    {
        let add = |answer: &mut Answer, read: Result<Option<String>, String>, what: &str| {
            let why = match read {
                Ok(None) => return,
                Ok(Some(found)) => format!("`{}` {what}", shown(&found)),
                Err(why) => format!("the changed files could not be read: {}", shown(&why)),
            };
            *answer = Answer { run: true, why };
        };
        if !self.release_image.run {
            add(
                &mut self.release_image,
                (reading.profile_code)(),
                "names debug_assertions, so its code differs in a release build",
            );
        }
        if !self.harness.run {
            add(
                &mut self.harness,
                (reading.harness_test)(),
                "is a harness test that the Flake gate selects for this change",
            );
        }
        self
    }
}

/// The answers for a pull request that changes `files`, `reading` what they hold
/// where the paths leave a job out. A Test shard wants `the_second_pass_alone`,
/// which the paths settle, and there are six: for it nothing is read.
pub fn decide_reading<P, H>(
    files: Result<&[String], &str>,
    themes: &[Theme],
    the_second_pass_alone: bool,
    reading: Reading<P, H>,
) -> Decision
where
    P: FnOnce() -> Result<Option<String>, String>,
    H: FnOnce() -> Result<Option<String>, String>,
{
    let decision = decide("pull_request", files, themes);
    if the_second_pass_alone {
        decision
    } else {
        decision.after_reading(reading)
    }
}

/// What becomes of the job Build, the kernel compiled for release and the
/// plugins, in a run on `event`: the workflow's own condition, in words, for the
/// summary.
pub fn release_build(event: &str, decision: &Decision) -> Answer {
    if event != "pull_request" {
        return Answer {
            run: true,
            why: format!("a {event} run skips nothing for what changed"),
        };
    }
    let kernel = if decision.release_image.run {
        "Cluster image compiles the kernel for release here"
    } else {
        "nothing here compiles the kernel for release"
    };
    Answer {
        run: false,
        why: format!(
            "a pull request leaves it to `main`; {kernel}, and Build tests builds the same plugins"
        ),
    }
}

/// The first of `files` that is a Rust file outside a crate's `tests/` and names
/// `debug_assertions` in one of `trees`: code compiled in one profile and not in
/// the other. Asked of both sides of a change, so that code taken out counts.
///
/// # Errors
///
/// When git cannot search a tree.
pub fn profile_code(
    root: &Path,
    files: &[String],
    trees: &[&str],
) -> Result<Option<String>, String> {
    let mut naming: Vec<String> = Vec::new();
    for tree in trees {
        let out = git_command(root)
            .args(["grep", "-l", "-z", "-F", "debug_assertions", tree])
            .args(["--", "*.rs"])
            .output()
            .map_err(|e| format!("git did not start: {e}"))?;
        // 1 is no match, and nothing else when git said nothing.
        if !out.status.success() && !(out.status.code() == Some(1) && out.stderr.is_empty()) {
            return Err(format!(
                "git grep failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
        let listed = String::from_utf8_lossy(&out.stdout);
        let before = format!("{tree}:");
        naming.extend(
            listed
                .split_terminator('\0')
                .filter_map(|entry| entry.strip_prefix(&before))
                .map(String::from),
        );
    }
    let in_tests = |path: &str| {
        let parts: Vec<&str> = path.split('/').collect();
        matches!(parts.as_slice(), ["tests", _, ..] | [_, _, "tests", _, ..])
    };
    Ok(files
        .iter()
        .find(|f| !in_tests(f) && naming.contains(f))
        .cloned())
}

/// The target of a harness test the Flake gate selects for what the checkout at
/// `root` changes since `base`, by the gate's own selection: it may pick one for
/// a word the test shares with a changed helper or fixture, when no path of the
/// harness changed. The gate takes such a test's binary from the harness's job.
///
/// # Errors
///
/// When the gate's selection fails.
pub fn selected_harness_test(root: &Path, base: &str) -> Result<Option<String>, String> {
    let message = |f: crate::flake_gate::Fail| f.message.unwrap_or_default();
    let pkgs = workspace_packages(root).map_err(message)?;
    let (picks, _) = select(root, base).map_err(message)?;
    Ok(picks
        .iter()
        .find(|p| prebuilt_groups(std::slice::from_ref(*p), &pkgs).contains(&PAGEFIND_HARNESS))
        .map(|p| p.target.clone()))
}

/// The paths in the output of `git diff --name-only -z`, held to the number of
/// files the pull request says it changes.
///
/// # Errors
///
/// When a path is not UTF-8, the last path is not ended, or there are fewer
/// paths than `expected`: the list is cut short.
pub fn paths_of(output: &[u8], expected: usize) -> Result<Vec<String>, String> {
    let text = std::str::from_utf8(output).map_err(|e| format!("a path is not UTF-8: {e}"))?;
    if !text.is_empty() && !text.ends_with('\0') {
        return Err("the list ends in the middle of a path".to_string());
    }
    let paths: Vec<String> = text.split_terminator('\0').map(String::from).collect();
    if paths.len() < expected {
        return Err(format!(
            "it holds {} of the pull request's {expected} files",
            paths.len()
        ));
    }
    Ok(paths)
}

/// The files the pull request checked out at `root` changes: what its merge
/// commit, which CI tests, changes of its first parent, the base. A renamed
/// file is listed under both names. Needs a checkout two commits deep.
///
/// # Errors
///
/// When `HEAD` is not a merge commit whose parents are here, git fails, or the
/// list is cut short ([`paths_of`]).
pub fn changed_files(root: &Path, expected: usize) -> Result<Vec<String>, String> {
    let git = |args: &[&str]| {
        let out = git_command(root)
            .args(args)
            .output()
            .map_err(|e| format!("git did not start: {e}"))?;
        if out.status.success() {
            Ok(out.stdout)
        } else {
            Err(format!(
                "git {} failed: {}",
                args[0],
                String::from_utf8_lossy(&out.stderr).trim()
            ))
        }
    };
    git(&["rev-parse", "--verify", "HEAD^2^{commit}"])
        .map_err(|e| format!("HEAD is not a merge commit with its parents here ({e})"))?;
    let listed = git(&[
        "diff",
        "--name-only",
        "--no-renames",
        "-z",
        "HEAD^1",
        "HEAD",
    ])?;
    paths_of(&listed, expected)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    /// The themes of a made up checkout: the standing two, one of them on a
    /// base, and three more.
    fn themes() -> Vec<Theme> {
        [
            ("cronaca", None),
            ("foglio", None),
            ("manuale", None),
            ("pietra", None),
            ("ramo", Some("foglio")),
            ("trovato_rs", Some("manuale")),
        ]
        .map(|(name, base)| Theme {
            name: name.to_string(),
            base: base.map(String::from),
        })
        .to_vec()
    }

    fn decided(files: &[&str]) -> Decision {
        let files: Vec<String> = files.iter().map(|f| (*f).to_string()).collect();
        decide("pull_request", Ok(&files), &themes())
    }

    /// (coverage, whether any theme is checked) for a pull request that
    /// changes `files`.
    fn answers(files: &[&str]) -> (bool, bool) {
        let d = decided(files);
        (d.coverage.run, d.themes.themes != Themes::None)
    }

    /// The `themes` output for a pull request that changes `files`.
    fn chosen(files: &[&str]) -> String {
        decided(files).themes.themes.to_string()
    }

    const STANDING: &str = r#"["pietra","trovato_rs"]"#;

    #[test]
    fn a_kernel_change_checks_the_standing_themes_once() {
        for path in [
            "crates/kernel/src/state.rs",
            "crates/kernel/migrations/2027_a.sql",
            "templates/page.html",
            "static/css/base.css",
            "assets/demo/themes.toml",
            "Cargo.lock",
            "a-path-nobody-listed",
            // Not a theme's own directory.
            "themes/README.md",
            "themes/foglio",
        ] {
            assert_eq!(chosen(&[path]), STANDING, "{path}");
            assert!(!decided(&[path]).second_pass.run, "{path}");
        }
    }

    #[test]
    fn a_theme_that_changed_is_checked_beside_the_standing_two() {
        assert_eq!(chosen(&["themes/pietra/theme.toml"]), STANDING);
        assert_eq!(
            chosen(&["themes/cronaca/templates/page.html"]),
            r#"["cronaca","pietra","trovato_rs"]"#
        );
        assert_eq!(
            chosen(&[
                "themes/manuale/static/css/manuale.css",
                "docs/groups.md",
                "themes/cronaca/theme.toml",
                "crates/kernel/src/state.rs",
            ]),
            r#"["cronaca","manuale","pietra","trovato_rs"]"#
        );
    }

    #[test]
    fn a_theme_on_a_changed_base_is_checked_too() {
        assert_eq!(
            chosen(&["themes/foglio/theme.toml"]),
            r#"["foglio","pietra","ramo","trovato_rs"]"#
        );
        assert_eq!(
            chosen(&["themes/ramo/theme.toml"]),
            r#"["pietra","ramo","trovato_rs"]"#
        );
    }

    #[test]
    fn a_deleted_theme_or_a_name_with_no_directory_is_not_named() {
        let d = decided(&["themes/gone/theme.toml", "themes/gone/static/a.css"]);
        assert_eq!(d.themes.themes.to_string(), STANDING);
        assert!(!d.themes.why.contains("gone"), "{d:?}");
        assert_eq!(chosen(&["themes/x\n::error::y/theme.toml"]), STANDING);
    }

    #[test]
    fn what_the_theme_jobs_run_checks_every_theme() {
        for path in [
            "tests/theme-a11y/specs/axe.spec.mjs",
            "tests/theme-a11y/package-lock.json",
            ".github/workflows/ci.yml",
            "scripts/ci-database-role.sh",
            "docker/postgres/init/10-roles.sql",
            "scripts/ci-theme-a11y-result.sh",
            "crates/ci-tools/src/changed_jobs.rs",
        ] {
            assert_eq!(chosen(&[path]), "all", "{path}");
            assert_eq!(
                chosen(&["docs/a.md", "themes/cronaca/theme.toml", path]),
                "all",
                "{path}"
            );
        }
    }

    #[test]
    fn a_checkout_whose_themes_cannot_be_told_checks_every_theme() {
        let files = ["crates/kernel/src/state.rs".to_string()];
        let without = |name: &str| {
            let mut t = themes();
            t.retain(|t| t.name != name);
            t
        };
        let mut odd = themes();
        odd.push(Theme {
            name: "a b".to_string(),
            base: None,
        });
        for t in [vec![], without("pietra"), without("trovato_rs"), odd] {
            let d = decide("pull_request", Ok(&files), &t);
            assert_eq!(d.themes.themes, Themes::All, "{t:?}");
        }
    }

    #[test]
    fn the_second_pass_runs_for_the_fixture_and_the_ci_alone() {
        for path in [
            "crates/kernel-test-common/src/lib.rs",
            "crates/kernel-test-common/Cargo.toml",
            "scripts/ci-test-shard.sh",
            ".config/ci-test-weights.txt",
            ".github/workflows/lean.yml",
            "crates/ci-tools/src/lib.rs",
        ] {
            let d = decided(&["docs/a.md", path]);
            assert!(d.second_pass.run, "{path}");
            assert!(d.second_pass.why.contains(path), "{d:?}");
        }
        for path in [
            "crates/kernel/tests/file_scan_slot_test.rs",
            "crates/kernel-test-common-more/src/lib.rs",
            "crates/kernel/src/state.rs",
            "Cargo.lock",
            "tests/theme-a11y/specs/axe.spec.mjs",
            "deploy/scripts/a.sh",
        ] {
            assert!(!decided(&[path]).second_pass.run, "{path}");
        }
    }

    #[test]
    fn a_mix_is_decided_by_its_widest_path() {
        let d = decided(&[
            "docs/groups.md",
            "crates/kernel/tests/a.rs",
            "crates/kernel-test-common/src/lib.rs",
            "themes/cronaca/theme.toml",
        ]);
        assert!(!d.coverage.run && d.second_pass.run, "{d:?}");
        assert_eq!(
            d.themes.themes.to_string(),
            r#"["cronaca","pietra","trovato_rs"]"#
        );
    }

    /// The demo site of the theme `name`, its own or the nearest base's. `None`
    /// when no theme on that chain has one, a chain that loops included.
    fn demo_site(root: &Path, themes: &[Theme], name: &str) -> Option<String> {
        let mut name = name.to_string();
        // A chain visits each theme once at most.
        for _ in themes {
            let manifest = manifest_in(&root.join("themes").join(&name)).unwrap();
            if let Some(site) = text_of(&manifest, "demo_site") {
                return Some(site);
            }
            name = text_of(&manifest, "base")?;
        }
        None
    }

    #[test]
    fn themes_built_on_each_other_have_no_demo_site() {
        let dir = tempfile::tempdir().unwrap();
        for (name, base) in [("a", "b"), ("b", "a"), ("own", "own")] {
            let theme = dir.path().join("themes").join(name);
            std::fs::create_dir_all(&theme).unwrap();
            std::fs::write(theme.join("theme.toml"), format!("base = \"{base}\"\n")).unwrap();
        }
        let themes = themes_in(dir.path()).unwrap();
        for name in ["a", "own"] {
            assert_eq!(demo_site(dir.path(), &themes, name), None, "{name}");
        }
    }

    #[test]
    fn the_standing_themes_exist_on_two_demo_sites() {
        let root = crate::paths::repo_root();
        let themes = themes_in(&root).unwrap();
        let site = |name: &str| {
            demo_site(&root, &themes, name).expect("a standing theme or a base of it has a site")
        };
        for name in STANDING_THEMES {
            assert!(themes.iter().any(|t| t.name == *name), "themes/{name}");
        }
        assert_ne!(site(STANDING_THEMES[0]), site(STANDING_THEMES[1]));
        let base = |name: &str| themes.iter().find(|t| t.name == name).unwrap().base.clone();
        assert_eq!(base("trovato_rs").as_deref(), Some("manuale"));
        assert_eq!(base("pietra"), None);
    }

    #[test]
    fn a_theme_whose_manifest_cannot_be_read_leaves_the_themes_unknown() {
        let dir = tempfile::tempdir().unwrap();
        let theme = |name: &str, text: &str| {
            let dir = dir.path().join("themes").join(name);
            std::fs::create_dir_all(&dir).unwrap();
            std::fs::write(dir.join("theme.toml"), text).unwrap();
        };
        assert!(themes_in(dir.path()).is_err());
        theme("b", "base = \"a\"\n");
        theme("a", "[defaults]\nbase = \"x\"\n");
        std::fs::create_dir_all(dir.path().join("themes/no-manifest")).unwrap();
        std::fs::write(dir.path().join("themes/README.md"), "").unwrap();
        let read = themes_in(dir.path()).unwrap();
        assert_eq!(read.len(), 2);
        assert_eq!((read[0].name.as_str(), &read[0].base), ("a", &None));
        assert_eq!(read[1].base.as_deref(), Some("a"));
        theme("c", "base = ");
        assert!(themes_in(dir.path()).unwrap_err().contains("theme.toml"));
    }

    /// Every script the theme jobs run is one whose change checks every theme.
    #[test]
    fn every_script_of_the_theme_jobs_checks_every_theme() {
        let root = crate::paths::repo_root();
        let workflow = std::fs::read_to_string(root.join(".github/workflows/ci.yml")).unwrap();
        let start = workflow
            .find("\n  theme-a11y-themes:\n")
            .expect("the theme-a11y-themes job");
        let jobs = &workflow[start..];
        let jobs = &jobs[..jobs.find("\n  terminology:\n").expect("the job after them")];
        let scripts: Vec<&str> = jobs
            .split(|c: char| c.is_whitespace() || "\"'()|;".contains(c))
            .map(|word| word.trim_start_matches("./"))
            .filter(|word| word.starts_with("scripts/ci-") && word.ends_with(".sh"))
            .collect();
        assert!(scripts.len() >= 3, "{scripts:?}");
        for script in scripts {
            assert!(checks_every_theme(script), "{script}");
        }
    }

    #[test]
    fn a_theme_template_or_a_stylesheet_runs_the_theme_checks_alone() {
        assert_eq!(
            answers(&["themes/foglio/templates/page.html"]),
            (false, true)
        );
        assert_eq!(answers(&["templates/page.html"]), (false, true));
        assert_eq!(answers(&["static/css/base.css"]), (false, true));
        assert_eq!(answers(&["assets/demo/themes.toml"]), (false, true));
        assert_eq!(
            answers(&["tests/theme-a11y/specs/axe.spec.mjs"]),
            (false, true)
        );
    }

    #[test]
    fn a_kernel_source_change_runs_the_theme_checks_alone() {
        assert_eq!(answers(&["crates/kernel/src/state.rs"]), (false, true));
        assert_eq!(
            answers(&["crates/kernel/migrations/2027_a.sql"]),
            (false, true)
        );
        assert_eq!(answers(&["crates/plugin-sdk/src/host.rs"]), (false, true));
    }

    #[test]
    fn a_plugin_no_demo_site_installs_runs_neither() {
        assert_eq!(
            answers(&["plugins/test_item_writer/src/lib.rs"]),
            (false, false)
        );
        assert_eq!(
            answers(&["plugins/trovato_oauth2/src/a/b.rs"]),
            (false, false)
        );
    }

    #[test]
    fn the_files_a_kernel_reads_from_a_plugin_directory_run_the_theme_checks() {
        for path in [
            "plugins/trovato_comments/trovato_comments.info.toml",
            "plugins/trovato_comments/templates/a.html",
            "plugins/trovato_comments/static/a.css",
            "plugins/trovato_comments/migrations/001_a.sql",
            "plugins/src/lib.rs",
        ] {
            assert_eq!(answers(&[path]), (false, true), "{path}");
        }
    }

    #[test]
    fn a_test_only_change_runs_neither() {
        assert_eq!(
            answers(&[
                "changelog.d/b365-file-scan-test-time.md",
                "upgrading.d/202612310000-a-note.md",
                "crates/kernel/tests/file_scan_slot_test.rs",
                "crates/kernel/tests/fixtures/access_cases.json",
                "crates/kernel-test-common/src/lib.rs",
            ]),
            (false, false)
        );
        // A source file named for tests is kernel source.
        assert_eq!(answers(&["crates/kernel/src/tests/a.rs"]), (false, true));
        // The theme and the administration checks are not Rust tests.
        assert_eq!(
            answers(&["tests/admin-a11y/specs/a.spec.mjs"]),
            (false, true)
        );
    }

    #[test]
    fn a_workflow_or_a_ci_script_runs_both() {
        for path in [
            ".github/workflows/ci.yml",
            "scripts/ci-build-plugins.sh",
            "scripts/ci-coverage-shard.sh",
            ".config/ci-test-weights.txt",
            ".config/nextest.toml",
            "crates/ci-tools/src/changed_jobs.rs",
            "docker/postgres/init/10-roles.sql",
            "rust-toolchain.toml",
        ] {
            assert_eq!(answers(&[path]), (true, true), "{path}");
        }
    }

    #[test]
    fn a_manifest_a_lock_file_or_a_build_script_runs_coverage_wherever_it_is() {
        assert_eq!(answers(&["Cargo.lock"]), (true, true));
        assert_eq!(answers(&["Cargo.toml"]), (true, true));
        assert_eq!(answers(&["plugins/trovato_blog/Cargo.toml"]), (true, true));
        assert_eq!(answers(&["crates/kernel/build.rs"]), (true, true));
        // The lock file the plugin build copies for the Ritrovo importer.
        assert_eq!(
            answers(&["crates/kernel/tests/fixtures/ritrovo-importer/Cargo.lock"]),
            (true, false)
        );
        assert_eq!(answers(&["crates/kernel/src/Cargo.toml.rs"]), (false, true));
    }

    #[test]
    fn the_advisory_pin_runs_coverage_and_no_theme_checks() {
        assert_eq!(answers(&[".cargo/advisory-db-pin"]), (true, false));
        assert_eq!(answers(&[".cargo/config.toml"]), (true, true));
    }

    #[test]
    fn documentation_deployment_and_models_run_neither() {
        assert_eq!(
            answers(&[
                "AGENTS.md",
                "docs/groups.md",
                "docs/screenshots/a.png",
                "deploy/aws/scripts/lib.sh",
                "verification/Trovato/Access.lean",
                "verification/tla/CacheGeneration.tla",
            ]),
            (false, false)
        );
        // A crate's README can be compiled in.
        assert_eq!(answers(&["crates/image-pipeline/README.md"]), (false, true));
        // A listed directory's name as the start of another's is not it.
        assert_eq!(answers(&["docs-site/a.html"]), (false, true));
    }

    #[test]
    fn one_unlisted_path_among_listed_ones_runs_the_theme_checks() {
        let mixed = &[
            "docs/groups.md",
            "crates/kernel/tests/a.rs",
            "static/js/a.js",
        ];
        assert_eq!(answers(mixed), (false, true));
        let d = decided(mixed);
        assert!(d.themes.why.contains("`static/js/a.js`"), "{d:?}");
        assert_eq!(answers(&["docs/groups.md", "scripts/a.sh"]), (true, true));
    }

    #[test]
    fn an_empty_or_an_unreadable_list_runs_everything() {
        for d in [
            decided(&[]),
            decide("pull_request", Err("git failed"), &themes()),
        ] {
            assert!(d.coverage.run && d.second_pass.run, "{d:?}");
            assert_eq!(d.themes.themes, Themes::All);
        }
        let d = decide("pull_request", Err("git failed"), &themes());
        assert!(d.themes.why.contains("git failed"), "{d:?}");
    }

    #[test]
    fn every_other_event_runs_everything_whatever_changed() {
        let docs = ["docs/groups.md".to_string()];
        for event in ["push", "workflow_dispatch", "schedule", ""] {
            let d = decide(event, Ok(&docs), &themes());
            assert!(d.coverage.run && d.second_pass.run, "{event}");
            assert_eq!(d.themes.themes, Themes::All, "{event}");
        }
    }

    /// Whether a pull request that changes `files` builds the release image.
    fn builds_the_image(files: &[&str]) -> bool {
        let files: Vec<String> = files.iter().map(|f| (*f).to_string()).collect();
        decide("pull_request", Ok(&files), &themes())
            .release_image
            .run
    }

    #[test]
    fn an_ordinary_change_builds_no_release_image() {
        for path in [
            "crates/kernel/src/state.rs",
            "crates/kernel/migrations/2027_a.sql",
            "crates/kernel/tests/cluster_test.rs",
            "plugins/trovato_blog/src/lib.rs",
            "plugins/trovato_blog/trovato_blog.info.toml",
            "templates/page.html",
            "themes/foglio/theme.toml",
            "docs/groups.md",
            "deploy/kubernetes/deployment.yaml",
            // A name that only holds a listed one.
            "docs/Dockerfile.md",
            "crates/kernel/src/build.rs.txt",
            // Scripts and tools that neither the jobs nor the Dockerfile run.
            "scripts/ci-lean-install-test.sh",
            "scripts/changelog-fold.sh",
            "scripts/ci-test-shard.sh",
            "deploy/aws/scripts/deploy.sh",
            "tests/theme-a11y/scripts/parts.mjs",
            "crates/ci-tools/src/shared_files.rs",
        ] {
            assert!(!builds_the_image(&[path]), "{path}");
        }
    }

    #[test]
    fn what_the_image_build_reads_specially_builds_the_release_image() {
        for path in [
            "Dockerfile",
            ".dockerignore",
            "rust-toolchain.toml",
            "Cargo.toml",
            "Cargo.lock",
            "crates/kernel/Cargo.toml",
            "plugins/trovato_blog/Cargo.toml",
            "crates/kernel/build.rs",
            ".cargo/config.toml",
            "docker-compose.yml",
            "docker-compose.cluster.yml",
            "compose.yaml",
            "docker/cluster/haproxy.cfg",
            ".github/workflows/ci.yml",
            ".github/docker-compose.cluster.ci.yml",
            "scripts/ci-check-image-contents.sh",
            "scripts/docker-recipe-manifests.pl",
            "scripts/ci-time-budgets.sh",
            "deploy/aws/scripts/test-restore-drill.sh",
            "deploy/aws/scripts/restore-site.sh",
            "tests/theme-a11y/scripts/unpack-kernel.sh",
            "crates/ci-tools/src/changed_jobs.rs",
        ] {
            assert!(builds_the_image(&[path]), "{path}");
            // Among ordinary paths too, and the reason names it.
            let files = ["crates/kernel/src/state.rs".to_string(), path.to_string()];
            let answer = decide("pull_request", Ok(&files), &themes()).release_image;
            assert!(answer.run && answer.why.contains(path), "{answer:?}");
        }
    }

    #[test]
    fn a_list_that_is_empty_unreadable_or_cut_short_builds_the_release_image() {
        assert!(builds_the_image(&[]));
        assert!(
            decide("pull_request", Err("git failed"), &themes())
                .release_image
                .run
        );
        let short = paths_of(b"docs/a.md\0", 2).unwrap_err();
        assert!(
            decide("pull_request", Err(&short), &themes())
                .release_image
                .run
        );
    }

    #[test]
    fn every_other_event_builds_the_release_image() {
        let docs = ["docs/groups.md".to_string()];
        for event in ["push", "workflow_dispatch", "schedule", ""] {
            assert!(
                decide(event, Ok(&docs), &themes()).release_image.run,
                "{event}"
            );
        }
    }

    /// The files of the checkout at `root` that `text`, a workflow or a script
    /// in `dir`, names in what is no comment: whatever their directory or
    /// language, by a path from the root or, with a `/` in it, from `dir`. A
    /// variable a path starts with is taken for either (`$ROOT/`, `$HERE/`).
    fn files_named(root: &Path, dir: &str, text: &str) -> Vec<String> {
        let resolve = |dir: &str, word: &str| {
            let mut parts: Vec<&str> = dir.split('/').filter(|p| !p.is_empty()).collect();
            for part in word.split('/') {
                match part {
                    "" | "." => {}
                    ".." => {
                        parts.pop()?;
                    }
                    _ => parts.push(part),
                }
            }
            // What a build wrote is there on one machine and not on the next.
            if parts.first() == Some(&"target") {
                return None;
            }
            let path = parts.join("/");
            // By the name the directory holds: a Mac opens a file by its name
            // in any case, so `$DOCKERFILE` would be `Dockerfile`.
            let file = root.join(&path);
            let held = std::fs::read_dir(file.parent()?)
                .ok()?
                .flatten()
                .any(|entry| Some(entry.file_name().as_os_str()) == file.file_name());
            (held && file.is_file()).then_some(path)
        };
        let mut files = Vec::new();
        for word in text
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .flat_map(|l| l.split(|c: char| c.is_whitespace() || "\"'`;()<>|&=,:".contains(c)))
        {
            let path = match word.split_once('/') {
                Some((first, rest)) if first.starts_with('$') => rest,
                _ => word,
            };
            files.extend(resolve("", path));
            if word.contains('/') {
                files.extend(resolve(dir, path));
            }
        }
        files.sort();
        files.dedup();
        files
    }

    /// Every file `text` names, and those the scripts among them name, but the
    /// `data`, which is only read.
    fn files_run(root: &Path, text: &str, data: &[&str]) -> Vec<String> {
        let mut found: Vec<String> = Vec::new();
        let mut next = files_named(root, "", text);
        while let Some(file) = next.pop() {
            if data.contains(&file.as_str()) || found.contains(&file) {
                continue;
            }
            let bytes = std::fs::read(root.join(&file)).unwrap();
            if bytes.starts_with(b"#!") {
                let dir = file.rsplit_once('/').map_or("", |(dir, _)| dir);
                next.extend(files_named(root, dir, &String::from_utf8_lossy(&bytes)));
            }
            found.push(file);
        }
        found.sort();
        found
    }

    #[test]
    fn a_script_is_found_whatever_its_directory_or_language() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write("tools/check-image.sh", "#!/bin/sh\n\"$HERE/../lib/a.sh\"\n");
        write("tools/check-image.py", "print()\n");
        write(
            "lib/a.sh",
            "#!/bin/sh\n. \"$(dirname \"$0\")/b\"\n# lib/c\n",
        );
        write("lib/b", "echo \"run c first\"\n");
        write("lib/c", "");
        write("notes.txt", "");
        write("target/ci/junit.xml", "");
        let run = |text: &str| files_run(dir.path(), text, &["notes.txt"]);
        assert_eq!(
            run("        run: ./tools/check-image.sh notes.txt target/ci/junit.xml\n"),
            ["lib/a.sh", "lib/b", "tools/check-image.sh"]
        );
        assert_eq!(
            run("        run: python3 tools/check-image.py x:y\n"),
            ["tools/check-image.py"]
        );
        assert!(run("  # ./tools/check-image.sh\n  run: ls tools ../a /etc/x\n").is_empty());
    }

    /// Every file the two cluster jobs or the `Dockerfile` run is one whose
    /// change builds the release image, and no script is listed that they do
    /// not run.
    #[test]
    fn every_script_of_the_cluster_jobs_and_the_dockerfile_is_on_the_list() {
        /// What they only read: a change to it is tested on either image.
        const DATA: &[&str] = &[
            ".config/ci-budgets.txt",
            ".config/ci-test-weights.txt",
            ".config/slow-tests.txt",
            "docs/deployment/restore-runbook.md",
            "docs/testing-ci.md",
        ];
        let root = crate::paths::repo_root();
        let workflow = std::fs::read_to_string(root.join(".github/workflows/ci.yml")).unwrap();
        let job = |from: &str, to: &str| {
            let at = workflow.find(&format!("\n  {from}:\n")).expect(from);
            let rest = &workflow[at..];
            rest[..rest.find(&format!("\n  {to}:\n")).expect(to)].to_string()
        };
        let text = [
            job("cluster", "cluster-image"),
            job("cluster-image", "cluster-layer"),
            std::fs::read_to_string(root.join("Dockerfile")).unwrap(),
        ]
        .join("\n");
        let run = files_run(&root, &text, DATA);
        let missing: Vec<&String> = run.iter().filter(|f| !needs_release_image(f)).collect();
        assert!(missing.is_empty(), "not on the list: {missing:?}");
        // The rule itself is asked by the `changes` job.
        let rule = "crates/ci-tools/";
        let extra: Vec<&&str> = RELEASE_IMAGE_FILES
            .iter()
            .filter(|f| !f.starts_with(rule) && !run.iter().any(|r| r == *f))
            .collect();
        assert!(extra.is_empty(), "listed, and run by neither: {extra:?}");
    }

    /// The `admin_modes` output for a pull request that changes `files`.
    fn modes(files: &[&str]) -> String {
        decided(files).admin_modes.modes.to_string()
    }

    const PAIR: &str = r#"["light","rtl"]"#;

    #[test]
    fn an_ordinary_change_checks_the_administration_in_the_standing_modes() {
        for path in [
            "crates/kernel/src/routes/admin.rs",
            "crates/kernel/migrations/2027_a.sql",
            "templates/admin/dashboard.html",
            "static/js/admin.js",
            "plugins/trovato_blog/templates/a.html",
            "plugins/trovato_blog/src/lib.rs",
            "docs/admin/inventory.md",
            "tests/theme-a11y/specs/axe.spec.mjs",
            // The theme checks' own, which these never run.
            "tests/theme-a11y/scripts/seed-site.sh",
            "tests/theme-a11y/scripts/manifest.test.mjs",
            "tests/theme-a11y/scripts/summary.mjs",
            "scripts/ci-test-shard.sh",
            ".github/workflows/lean.yml",
            "Cargo.lock",
            "a-path-nobody-listed",
            // Names that only hold a listed one.
            "static/base.css.md",
            "tests/admin-a11y-more/a.mjs",
        ] {
            assert_eq!(modes(&[path]), PAIR, "{path}");
        }
        let why = decided(&["crates/kernel/src/state.rs"]).admin_modes.why;
        assert!(why.contains("main"), "{why}");
    }

    #[test]
    fn a_change_that_cannot_reach_the_administration_skips_its_checks() {
        let safe = [
            "crates/kernel/tests/file_scan_slot_test.rs",
            "crates/kernel/tests/fixtures/a.css",
            "crates/kernel-test-common/src/lib.rs",
            "changelog.d/b365-file-scan-test-time.md",
            "upgrading.d/202612310000-a-note.md",
            "docs/groups.md",
            "docs/design/themes.md",
            "docs/administration.md",
            "verification/Trovato/Access.lean",
            "deploy/aws/scripts/lib.sh",
            "KNOWN-ISSUES.md",
            ".cargo/advisory-db-pin",
        ];
        for path in safe {
            assert_eq!(modes(&[path]), "none", "{path}");
        }
        assert_eq!(modes(&safe), "none");
        let why = decided(&safe).admin_modes.why;
        assert!(why.contains("main"), "{why}");
    }

    #[test]
    fn whatever_is_not_proven_safe_runs_the_administrations_checks() {
        for path in [
            "crates/kernel/src/state.rs",
            "crates/kernel/src/tests/a.rs",
            "crates/kernel/migrations/2027_a.sql",
            "crates/kernel/Cargo.toml",
            "crates/kernel-test-common/Cargo.toml",
            "crates/image-pipeline/README.md",
            "templates/admin/dashboard.html",
            "static/css/admin.css",
            // The seeded site runs compiled plugins, which no theme site does.
            "plugins/trovato_blog/src/lib.rs",
            "plugins/test_plugin_api/src/lib.rs",
            "plugins/trovato_blog/tests/a.rs",
            "tests/admin-a11y/specs/axe.spec.mjs",
            "tests/admin-a11y/fixtures/b629/README.md",
            // `routes.mjs` reads the inventory.
            "docs/admin/inventory.md",
            "docs/admin/accessibility.md",
            ".cargo/config.toml",
            "Cargo.lock",
            "scripts/ci-test-shard.sh",
            "a-path-nobody-listed",
            "docs",
            "docs-site/a.html",
        ] {
            assert_ne!(modes(&[path]), "none", "{path}");
            // One of them among safe paths is enough, wherever it stands.
            assert_ne!(modes(&["docs/groups.md", path]), "none", "{path}");
            assert_ne!(modes(&[path, "docs/groups.md"]), "none", "{path}");
        }
    }

    /// The two lists differ in what the administration's site has and a
    /// theme's has not: compiled plugins, and `docs/admin/`.
    #[test]
    fn the_administrations_list_is_the_themes_without_plugins_and_the_inventory() {
        for (path, theme, admin) in [
            ("docs/groups.md", true, true),
            ("docs/admin/inventory.md", true, false),
            ("plugins/trovato_blog/src/lib.rs", true, false),
            ("crates/kernel/src/state.rs", false, false),
        ] {
            assert_eq!(cannot_change_a_theme(path), theme, "{path}");
            assert_eq!(cannot_change_the_administration(path), admin, "{path}");
        }
    }

    /// `text` without the lines that are only a comment.
    fn code_of(text: &str) -> String {
        text.lines()
            .filter(|l| {
                let l = l.trim_start();
                !["#", "//", "* ", "/*"].iter().any(|c| l.starts_with(c))
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// `text` with the strings that only a comma stands between made one path:
    /// `'a', 'b'` is `'a/b'`.
    fn joined(text: &str) -> String {
        let quote = |c: char| "'\"`".contains(c);
        let mut out = String::new();
        let mut rest = text;
        while let Some(at) = rest.find(quote) {
            out.push_str(&rest[..at]);
            let after = &rest[at + 1..];
            let next = after
                .trim_start()
                .strip_prefix(',')
                .map(str::trim_start)
                .filter(|next| next.starts_with(quote));
            if let Some(next) = next {
                out.push('/');
                rest = &next[1..];
            } else {
                out.push_str(&rest[at..=at]);
                rest = after;
            }
        }
        out + rest
    }

    /// The words of `text`, comments aside, that name a path of the list that
    /// skips the administration's checks, or a directory of it: from the root,
    /// from anywhere below it (`../../docs/a.md`, `$ROOT/docs/a.md`), or as the
    /// pieces of a path put together (`join(root, 'docs', 'a.md')`), which are
    /// read as one. It takes no file to exist, and a word that only looks like
    /// such a path counts.
    fn safe_paths_in(text: &str) -> Vec<String> {
        joined(&code_of(text))
            .split(|c: char| c.is_whitespace() || "\"'`;()<>|&=,:{}[]".contains(c))
            .filter(|word| {
                let parts: Vec<&str> = word
                    .split('/')
                    .filter(|p| !p.is_empty() && *p != ".")
                    .collect();
                let safe = |path: &str| {
                    cannot_change_the_administration(path)
                        || cannot_change_the_administration(&format!("{path}/x"))
                };
                // A single name ending in `.md` is a file of the root only
                // where nothing but the way there stands before it.
                let from_root = parts
                    .iter()
                    .skip_while(|p| **p == ".." || p.starts_with('$'))
                    .count();
                (0..parts.len()).any(|at| {
                    let rest = &parts[at..];
                    (rest.len() > 1 || rest.len() == from_root || !rest[0].ends_with(".md"))
                        && safe(&rest.join("/"))
                })
            })
            .map(String::from)
            .collect()
    }

    #[test]
    fn a_read_of_a_listed_path_is_found_however_it_is_written() {
        for (text, found) in [
            ("run: cat docs/groups.md", "docs/groups.md"),
            (
                "readFileSync(join(here, '../../docs/design/a.md'))",
                "../../docs/design/a.md",
            ),
            ("join(root, 'docs')", "docs"),
            ("join(root, 'docs', 'design')", "docs/design"),
            (
                "join(root, 'crates', 'kernel', 'tests', 'fixtures', 'a.json')",
                "crates/kernel/tests/fixtures/a.json",
            ),
            (
                "join(\n  root,\n  \"crates\",\n  \"kernel-test-common\",\n  \"src\",\n)",
                "crates/kernel-test-common/src",
            ),
            (
                "join('.cargo', 'advisory-db-pin')",
                ".cargo/advisory-db-pin",
            ),
            ("  cp -r \"$ROOT/deploy\" .", "$ROOT/deploy"),
            ("source \"${ROOT}/verification/a.sh\"", "/verification/a.sh"),
            ("cat changelog.d/*.md", "changelog.d/*.md"),
            ("ls upgrading.d/", "upgrading.d/"),
            (
                "import '../../../crates/kernel/tests/fixtures/a.json'",
                "../../../crates/kernel/tests/fixtures/a.json",
            ),
            (
                "ls crates/kernel-test-common/src",
                "crates/kernel-test-common/src",
            ),
            ("cat .cargo/advisory-db-pin", ".cargo/advisory-db-pin"),
            ("cat \"$ROOT/README.md\"", "$ROOT/README.md"),
            ("open('../../KNOWN-ISSUES.md')", "../../KNOWN-ISSUES.md"),
            ("grep x *.md", "*.md"),
        ] {
            assert_eq!(safe_paths_in(text), [found], "{text}");
        }
        for text in [
            "  # docs/groups.md",
            "// see docs/design/display.md",
            "readFileSync('../../docs/admin/inventory.md')",
            "join(root, 'docs', 'admin', 'inventory.md')",
            "goto('/admin/content')",
            "cat tests/admin-a11y/fixtures/b629/README.md",
            "cargo build -p trovato-kernel --bin trovato",
        ] {
            assert_eq!(safe_paths_in(text), Vec::<String>::new(), "{text}");
        }
    }

    /// The modules a module at `file` takes by a relative path.
    fn imports_of(root: &Path, file: &str) -> Vec<String> {
        let dir = root.join(file).parent().unwrap().to_path_buf();
        let text = code_of(&std::fs::read_to_string(root.join(file)).unwrap());
        text.split(['\'', '"', '`'])
            .filter(|word| word.starts_with("./") || word.starts_with("../"))
            .filter(|word| word.ends_with(".mjs") || word.ends_with(".js"))
            .filter_map(|word| dir.join(word).canonicalize().ok())
            .map(|path| {
                let path = path.strip_prefix(root.canonicalize().unwrap()).unwrap();
                path.to_str().unwrap().to_string()
            })
            .collect()
    }

    /// The files among `next` and every module they import, in turn, each
    /// found to name no path that skips the administration's checks; or the
    /// first that does, with what it names.
    fn read_by_the_checks(
        root: &Path,
        mut next: Vec<String>,
    ) -> Result<Vec<String>, (String, Vec<String>)> {
        // The rule names the paths to list them; the modes job takes one line of
        // it, and a change to it checks every mode.
        const RULE: &str = "crates/ci-tools/src/changed_jobs.rs";
        assert!(checks_every_mode(RULE));
        let mut read: Vec<String> = Vec::new();
        while let Some(file) = next.pop() {
            // A compiled plugin is what a build wrote.
            if file.ends_with(".wasm") || file == RULE || read.contains(&file) {
                continue;
            }
            let bytes = std::fs::read(root.join(&file)).unwrap();
            let found = safe_paths_in(&String::from_utf8_lossy(&bytes));
            if !found.is_empty() {
                return Err((file, found));
            }
            if file.ends_with(".mjs") || file.ends_with(".js") {
                next.extend(imports_of(root, &file));
            }
            read.push(file);
        }
        Ok(read)
    }

    #[test]
    fn a_read_is_found_through_every_module_between() {
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, text: &str| std::fs::write(dir.path().join(name), text).unwrap();
        write("a.spec.mjs", "import { b } from './b.js';\n");
        write(
            "b.js",
            "import { c } from './c.js';\nimport './a.spec.mjs';\n",
        );
        write("c.js", "");
        let read = || read_by_the_checks(dir.path(), vec!["a.spec.mjs".to_string()]);
        assert_eq!(read().unwrap(), ["a.spec.mjs", "b.js", "c.js"]);
        write("c.js", "readFileSync('../docs/groups.md');\n");
        let found = vec!["../docs/groups.md".to_string()];
        assert_eq!(read().unwrap_err(), ("c.js".to_string(), found));
    }

    /// The administration's jobs in `ci.yml`, the kernel's among them.
    fn administrations_jobs(root: &Path) -> String {
        let workflow = std::fs::read_to_string(root.join(".github/workflows/ci.yml")).unwrap();
        let start = workflow
            .find("\n  admin-a11y-modes:\n")
            .expect("the admin-a11y-modes job");
        let jobs = &workflow[start..];
        let end = jobs
            .find("\n  theme-a11y-themes:\n")
            .expect("the job after them");
        jobs[..end].to_string()
    }

    /// The list that skips the administration's checks holds while nothing
    /// they run reads a path on it: their jobs, every script those run, and the
    /// specs with what they import. If this fails, take the path off the list
    /// (`cannot_change_the_administration`), or do not read it.
    #[test]
    fn nothing_the_administrations_checks_run_reads_a_path_that_skips_them() {
        let root = crate::paths::repo_root();
        let jobs = administrations_jobs(&root);
        assert_eq!(safe_paths_in(&jobs), Vec::<String>::new(), "the jobs");
        // Their kernel is the program alone: with the tests or every target, the
        // directories of tests would be compiled into what they run.
        for line in jobs.lines().filter(|l| l.contains("cargo ")) {
            for word in ["test", "--all-targets", "--tests", "--workspace", "--all"] {
                assert!(!line.split_whitespace().any(|w| w == word), "{line}");
            }
        }

        let mut files = files_run(&root, &jobs, &[]);
        for name in ["global-setup.mjs", "playwright.config.mjs", "package.json"] {
            files.push(format!("tests/admin-a11y/{name}"));
        }
        for dir in ["tests/admin-a11y/scripts", "tests/admin-a11y/specs"] {
            for entry in std::fs::read_dir(root.join(dir)).unwrap() {
                let name = entry.unwrap().file_name().into_string().unwrap();
                files.push(format!("{dir}/{name}"));
            }
        }
        let read = read_by_the_checks(&root, files)
            .unwrap_or_else(|(file, found)| panic!("{file} reads {found:?}"));
        for file in [
            "scripts/ci-database-role.sh",
            "tests/admin-a11y/routes.mjs",
            "tests/admin-a11y/scripts/seed-site.sh",
            "tests/admin-a11y/specs/axe.spec.mjs",
            "tests/theme-a11y/scripts/parts.mjs",
            "tests/theme-a11y/scripts/unpack-kernel.sh",
        ] {
            assert!(read.iter().any(|f| f == file), "{file} was not read");
        }
    }

    #[test]
    fn a_stylesheet_or_what_the_checks_run_on_checks_every_mode() {
        for path in [
            "static/css/admin.css",
            "static/css/base.CSS",
            "themes/foglio/static/css/foglio.css",
            "plugins/trovato_comments/static/a.css",
            "a.scss",
            "tests/admin-a11y/specs/axe.spec.mjs",
            "tests/admin-a11y/scripts/costs.json",
            "tests/theme-a11y/scripts/parts.mjs",
            "tests/theme-a11y/scripts/costs.json",
            "tests/theme-a11y/scripts/unpack-kernel.sh",
            "scripts/ci-admin-a11y-modes.sh",
            "scripts/ci-admin-a11y-result.sh",
            "scripts/ci-database-role.sh",
            "docker/postgres/init/10-roles.sql",
            ".github/workflows/ci.yml",
            "crates/ci-tools/src/changed_jobs.rs",
            "crates/ci-tools/src/bin/ci-changed-jobs.rs",
        ] {
            assert_eq!(modes(&[path]), "all", "{path}");
            // In a mix too, and the reason names it.
            let d = decided(&["docs/a.md", "crates/kernel/src/state.rs", path]);
            assert_eq!(d.admin_modes.modes, Modes::All, "{path}");
            assert!(d.admin_modes.why.contains(path), "{d:?}");
        }
    }

    #[test]
    fn a_list_nobody_can_read_or_another_event_checks_every_mode() {
        assert_eq!(modes(&[]), "all");
        let short = paths_of(b"docs/a.md\0", 2).unwrap_err();
        for why in ["git failed", short.as_str()] {
            let d = decide("pull_request", Err(why), &themes());
            assert_eq!(d.admin_modes.modes, Modes::All, "{why}");
            assert!(d.admin_modes.why.contains(why), "{d:?}");
        }
        let docs = ["docs/groups.md".to_string()];
        for event in ["push", "workflow_dispatch", "schedule", ""] {
            let d = decide(event, Ok(&docs), &themes());
            assert_eq!(d.admin_modes.modes, Modes::All, "{event}");
        }
        // The modes do not wait on the themes of the checkout.
        let kernel = ["crates/kernel/src/state.rs".to_string()];
        let d = decide("pull_request", Ok(&kernel), &[]);
        assert_eq!(d.admin_modes.modes.to_string(), PAIR);
    }

    /// Both are projects of the checks, `npm test` runs them, and `light`,
    /// which many specs run in alone, is one.
    #[test]
    fn the_standing_modes_are_modes_of_the_checks() {
        let root = crate::paths::repo_root().join("tests/admin-a11y");
        let config = std::fs::read_to_string(root.join("playwright.config.mjs")).unwrap();
        let package = std::fs::read_to_string(root.join("package.json")).unwrap();
        let package: serde_json::Value = serde_json::from_str(&package).unwrap();
        let test = package["scripts"]["test"].as_str().unwrap();
        for mode in STANDING_MODES {
            assert!(config.contains(&format!("name: '{mode}',")), "{mode}");
            let project = format!("--project={mode}");
            assert!(test.split(' ').any(|word| word == project), "{mode}");
        }
        assert!(STANDING_MODES.contains(&"light"));
    }

    /// Every file the administration's jobs run is one whose change checks
    /// every mode.
    #[test]
    fn every_script_of_the_administrations_jobs_checks_every_mode() {
        let root = crate::paths::repo_root();
        let run = files_run(&root, &administrations_jobs(&root), &[]);
        assert!(run.len() >= 5, "{run:?}");
        // A compiled plugin is what a build wrote: there on one machine and not on
        // the next.
        let missing: Vec<&String> = run
            .iter()
            .filter(|f| !f.ends_with(".wasm") && !checks_every_mode(f))
            .collect();
        assert!(missing.is_empty(), "not on the list: {missing:?}");
        // What the dealing of the parts takes from the theme checks.
        let parts = std::fs::read_to_string(root.join("tests/admin-a11y/scripts/parts.mjs"));
        let parts = parts.unwrap();
        let taken: Vec<&str> = parts
            .split('\'')
            .filter_map(|word| word.strip_prefix("../../"))
            .collect();
        assert!(!taken.is_empty());
        for file in taken {
            assert!(checks_every_mode(&format!("tests/{file}")), "{file}");
        }
    }

    #[test]
    fn a_list_cut_short_is_not_read() {
        assert_eq!(paths_of(b"a\0b c\n\0", 2).unwrap(), ["a", "b c\n"]);
        // A rename is two paths and one file of the pull request.
        assert_eq!(paths_of(b"a\0b\0", 1).unwrap().len(), 2);
        assert!(paths_of(b"a\0b", 1).unwrap_err().contains("middle"));
        assert!(paths_of(b"a\0", 2).unwrap_err().contains("1 of"));
        assert!(paths_of(b"", 1).is_err());
        assert!(paths_of(b"\xff\0", 1).is_err());
    }

    fn git(root: &Path, args: &[&str]) {
        let out = git_command(root)
            .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
            .args([
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    #[test]
    fn the_files_are_what_the_merge_commit_changes_of_the_base() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let write = |name: &str| std::fs::write(root.join(name), format!("{name}\n")).unwrap();
        git(root, &["init", "-q", "-b", "main"]);
        write("old name");
        git(root, &["add", "."]);
        git(root, &["commit", "-q", "-m", "base"]);
        assert!(changed_files(root, 1).unwrap_err().contains("merge commit"));

        git(root, &["checkout", "-q", "-b", "topic"]);
        git(root, &["mv", "old name", "new"]);
        git(root, &["commit", "-q", "-m", "rename"]);
        git(root, &["checkout", "-q", "main"]);
        write("only on main");
        git(root, &["add", "."]);
        git(root, &["commit", "-q", "-m", "main moves"]);
        git(root, &["merge", "-q", "--no-ff", "-m", "merge", "topic"]);
        assert_eq!(changed_files(root, 1).unwrap(), ["new", "old name"]);
        assert!(changed_files(root, 3).unwrap_err().contains("2 of"));
    }

    #[test]
    fn a_file_name_cannot_write_a_log_line_a_command_or_markdown() {
        let name = "a\n::error::x\r##[add-mask]`**b**`<i>\u{202e}";
        for path in [name.to_string(), format!("scripts/{name}")] {
            let d = decide("pull_request", Ok(&[path]), &themes());
            for why in [
                &d.coverage.why,
                &d.themes.why,
                &d.second_pass.why,
                &d.release_image.why,
                &d.admin_modes.why,
            ] {
                assert!(
                    !why.contains(['\n', '\r', '#', '*', '<', '\u{202e}']),
                    "{why}"
                );
                assert!(!why.contains("::"), "{why}");
                // The pair around the path, and in Coverage's other reason `main`'s.
                assert_eq!(why.matches('`').count(), 2, "{why}");
            }
        }
        assert_eq!(shown("docs/a-b_c+d@2 e.md"), "docs/a-b_c+d@2 e.md");
    }

    /// The lines of a workflow, a shell script or a module that use a plugin
    /// or a compiled module; whole line comments do not count.
    fn plugin_uses(text: &str) -> Vec<&str> {
        text.lines()
            .filter(|l| {
                let l = l.trim_start();
                !["#", "//", "*", "/*"].iter().any(|c| l.starts_with(c))
            })
            .filter(|l| {
                let l = l.to_lowercase();
                l.contains("wasm") || l.contains("plugin")
            })
            .collect()
    }

    #[test]
    fn a_plugin_named_in_a_comment_is_not_a_use_of_one() {
        assert!(plugin_uses("# no plugin here\n  // nor a wasm one\nrun: true\n").is_empty());
        assert_eq!(plugin_uses("tar -xf admin-a11y-plugins.tar\n").len(), 1);
        assert_eq!(plugin_uses("  cp a.WASM b\n").len(), 1);
    }

    /// The rule for a plugin's code holds while the theme sites run no
    /// compiled plugin. If this fails, the theme job, a script it runs or a
    /// spec builds, unpacks or enables one, or the kernel's artifact carries
    /// more than the kernel: take `plugins/*/src/` off the list, or list the
    /// plugins that are used.
    #[test]
    fn the_theme_sites_run_no_compiled_plugin() {
        let root = crate::paths::repo_root();
        let read = |path: &str| std::fs::read_to_string(root.join(path)).unwrap();
        let workflow = read(".github/workflows/ci.yml");
        let start = workflow
            .find("\n  theme-a11y:\n")
            .expect("the theme-a11y job");
        let job = &workflow[start..];
        let job = &job[..job.find("\n  theme-a11y-all:\n").expect("the job after it")];
        assert_eq!(plugin_uses(job), Vec::<&str>::new(), "the theme-a11y job");
        // Every script the job runs, and all of the checks' own directory.
        let mut files: Vec<String> = job
            .split(|c: char| c.is_whitespace() || c == '"')
            .map(|word| word.trim_start_matches("./"))
            .filter(|word| word.contains("scripts/") && word.ends_with(".sh"))
            .map(String::from)
            .collect();
        assert!(
            files.iter().any(|f| f.ends_with("unpack-kernel.sh")),
            "{files:?}"
        );
        for dir in ["tests/theme-a11y/scripts", "tests/theme-a11y/specs"] {
            for entry in std::fs::read_dir(root.join(dir)).unwrap() {
                let name = entry.unwrap().file_name().into_string().unwrap();
                files.push(format!("{dir}/{name}"));
            }
        }
        for file in &files {
            assert_eq!(plugin_uses(&read(file)), Vec::<&str>::new(), "{file}");
        }
        // The one artifact the job takes holds the kernel and its commit.
        assert_eq!(job.matches("actions/download-artifact@").count(), 1);
        assert!(job.contains("name: prebuilt-a11y-kernel\n"));
        assert!(workflow.contains("tar -C target/debug -cf - trovato trovato.commit | zstd"));
    }

    /// Whether a pull request that changes `files` runs the harness.
    fn runs_harness(files: &[&str]) -> bool {
        decided(files).harness.run
    }

    #[test]
    fn a_change_that_is_no_search_code_skips_the_harness() {
        let ordinary = [
            "crates/kernel/src/routes/admin.rs",
            "crates/kernel/src/content/item_service.rs",
            "crates/kernel/src/state.rs",
            "crates/kernel/migrations/2027_a.sql",
            "crates/kernel/tests/search_index_writers_test.rs",
            "crates/kernel/tests/cron/a.rs",
            // Scheduled work that is no search.
            "crates/kernel/src/cron/tap_turns.rs",
            "crates/kernel/src/cron/tasks.rs",
            "crates/kernel-test-common/src/lib.rs",
            "plugins/trovato_search/src/lib.rs",
            "templates/search.html",
            "static/js/search.js",
            "docs/design/incremental-search-index.md",
            "changelog.d/a.md",
            ".cargo/advisory-db-pin",
            ".github/workflows/lean.yml",
            "scripts/ci-test-shard.sh",
            "crates/ci-tools/src/shared_files.rs",
            // Names that only hold a listed one.
            "crates/search-index-more/src/lib.rs",
            "crates/kernel/src/cron.rs.txt",
            "docs/Dockerfile.md",
        ];
        for path in ordinary {
            assert!(!runs_harness(&[path]), "{path}");
        }
        let answer = decided(&ordinary).harness;
        assert!(!answer.run && answer.why.contains("`main`"), "{answer:?}");
    }

    #[test]
    fn search_code_and_what_the_harness_job_runs_on_run_the_harness() {
        for path in [
            "crates/pagefind-harness/corpus/a.html",
            "crates/pagefind-harness/Cargo.lock",
            "crates/pagefind-harness/tests/tokenizer_parity.rs",
            "crates/search-index/src/codec.rs",
            "crates/search-index/assets/pagefind-1.3.0/pagefind.js",
            "crates/kernel/src/cron/mod.rs",
            "crates/kernel/src/cron/pagefind.rs",
            "crates/kernel/src/cron/search_index.rs",
            "crates/kernel/src/cron/search_update.rs",
            "crates/kernel/src/search/index_queue.rs",
            "crates/kernel/src/content/body_field.rs",
            "crates/kernel/src/display/lens.rs",
            "crates/kernel/src/display/prepare.rs",
            "crates/kernel/src/display/tree.rs",
            "crates/kernel/src/models/comment.rs",
            "crates/kernel/src/routes/helpers.rs",
            "Cargo.toml",
            "Cargo.lock",
            "crates/kernel/Cargo.toml",
            "crates/kernel/build.rs",
            "rust-toolchain.toml",
            "clippy.toml",
            ".rustfmt.toml",
            ".cargo/config.toml",
            "Dockerfile",
            ".github/workflows/ci.yml",
            "scripts/flake-gate.sh",
            "scripts/ci-pack-prebuilt.sh",
            "scripts/ci-tools-bin.sh",
            "crates/ci-tools/src/flake_gate/run.rs",
            "crates/ci-tools/src/changed_jobs.rs",
            "crates/ci-tools/src/bin/ci-changed-jobs.rs",
        ] {
            assert!(runs_harness(&[path]), "{path}");
            // Among ordinary paths too, and the reason names it.
            let answer = decided(&["docs/a.md", "crates/kernel/src/state.rs", path]).harness;
            assert!(answer.run && answer.why.contains(path), "{answer:?}");
        }
    }

    #[test]
    fn a_list_nobody_can_read_or_another_event_runs_the_harness() {
        assert!(runs_harness(&[]));
        let short = paths_of(b"docs/a.md\0", 2).unwrap_err();
        for why in ["git failed", short.as_str()] {
            let answer = decide("pull_request", Err(why), &themes()).harness;
            assert!(answer.run && answer.why.contains(why), "{answer:?}");
        }
        let docs = ["docs/groups.md".to_string()];
        for event in ["push", "workflow_dispatch", "schedule", ""] {
            assert!(decide(event, Ok(&docs), &themes()).harness.run, "{event}");
        }
    }

    /// The text of the job `name` in `ci.yml`, to the next one.
    fn job_text(root: &Path, name: &str) -> String {
        let workflow = std::fs::read_to_string(root.join(".github/workflows/ci.yml")).unwrap();
        let at = workflow.find(&format!("\n  {name}:\n")).expect(name);
        let mut lines = workflow[at + 1..].lines();
        let first = lines.next().unwrap();
        let rest =
            lines.take_while(|l| !(l.starts_with("  ") && l[2..].starts_with(char::is_alphabetic)));
        std::iter::once(first)
            .chain(rest)
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// Every file the harness's job runs is one whose change runs it.
    #[test]
    fn every_script_of_the_harness_job_runs_the_harness() {
        let root = crate::paths::repo_root();
        let run = files_run(&root, &job_text(&root, "pagefind-harness"), &[]);
        for script in ["scripts/flake-gate.sh", "scripts/ci-pack-prebuilt.sh"] {
            assert!(run.iter().any(|f| f == script), "{run:?}");
        }
        let missing: Vec<&String> = run.iter().filter(|f| !runs_the_harness(f)).collect();
        assert!(missing.is_empty(), "not on the list: {missing:?}");
    }

    /// Every kernel file the code that builds the index calls is on the list,
    /// or here with the reason it is not; and the list names only files there
    /// are.
    #[test]
    fn what_the_search_index_is_built_from_runs_the_harness() {
        const LEFT_OUT: &[&str] = &[
            // Which items a visitor may see: a service over a database, which no
            // test of the harness has.
            "content/mod.rs",
            // Types, ids and the boxing of a future: nothing of the index's text.
            "models/mod.rs",
            "models/role.rs",
            "models/stage.rs",
            "shallow.rs",
            "tap/mod.rs",
            // What a page draws around a field's text, or in place of it: scripts,
            // widths, maps and spreads; and the check of a template's source.
            "display/behaviour.rs",
            "display/cell_width.rs",
            "display/lint.rs",
            "display/map.rs",
            "display/maps.rs",
            "display/spread.rs",
            // The files a plugin declares its display in: the harness loads none.
            "display/plugin_defs.rs",
        ];
        let root = crate::paths::repo_root();
        let src = root.join("crates/kernel/src");
        let mut called: Vec<String> = Vec::new();
        for file in ["pagefind", "search_index", "search_update"] {
            let text = std::fs::read_to_string(src.join(format!("cron/{file}.rs"))).unwrap();
            let text = text.split("#[cfg(test)]").next().unwrap();
            for path in text.split("crate::").skip(1) {
                let path: String = path
                    .chars()
                    .take_while(|c| c.is_ascii_alphanumeric() || "_:".contains(*c))
                    .collect();
                // The modules alone: a Mac finds `comment.rs` for the type `Comment`.
                let parts: Vec<&str> = path
                    .split("::")
                    .take_while(|p| p.starts_with(|c: char| c.is_ascii_lowercase()))
                    .collect();
                let file = (1..=parts.len()).rev().find_map(|n| {
                    let module = parts[..n].join("/");
                    [format!("{module}.rs"), format!("{module}/mod.rs")]
                        .into_iter()
                        .find(|f| src.join(f).is_file())
                });
                called.push(file.unwrap_or_else(|| panic!("crate::{path} is in no file")));
            }
        }
        // A method is called on a value, and no `crate::` path names its file: the
        // display code that writes a field as text is followed from sibling to
        // sibling, through every file of it that is on the list.
        for file in HARNESS_FILES {
            let Some(name) = file.strip_prefix("crates/kernel/src/display/") else {
                continue;
            };
            let text = std::fs::read_to_string(src.join("display").join(name)).unwrap();
            for line in text.lines().filter(|l| !l.trim_start().starts_with("//")) {
                for path in line.split("super::").skip(1) {
                    let module: String = path
                        .chars()
                        .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                        .collect();
                    let sibling = format!("display/{module}.rs");
                    // Else an item of the module itself, or of the file a unit
                    // test sits in.
                    if src.join(&sibling).is_file() {
                        called.push(sibling);
                    }
                }
            }
        }
        for file in ["display/tree.rs", "display/prepare.rs"] {
            assert!(called.iter().any(|f| f == file), "{called:?}");
        }
        called.sort();
        called.dedup();
        assert!(called.len() > 8, "{called:?}");
        let missing: Vec<&String> = called
            .iter()
            .filter(|f| !LEFT_OUT.contains(&f.as_str()))
            .filter(|f| !runs_the_harness(&format!("crates/kernel/src/{f}")))
            .collect();
        assert!(
            missing.is_empty(),
            "neither listed nor left out: {missing:?}"
        );
        for path in HARNESS_DIRS.iter().chain(HARNESS_FILES) {
            assert!(root.join(path).exists(), "{path}");
        }
    }

    /// A new file of `cron/` is search code, or named here as none.
    #[test]
    fn every_file_of_the_scheduled_work_is_search_code_or_left_out() {
        const LEFT_OUT: &[&str] = &[
            // The order in which the sites take their turns.
            "tap_turns.rs",
            // Clean up, and the check for a new release.
            "tasks.rs",
        ];
        let cron = "crates/kernel/src/cron";
        let mut left_out: Vec<String> = Vec::new();
        for entry in std::fs::read_dir(crate::paths::repo_root().join(cron)).unwrap() {
            let entry = entry.unwrap();
            let mut name = entry.file_name().into_string().unwrap();
            if entry.path().is_dir() {
                name.push_str("/a.rs");
            }
            if !runs_the_harness(&format!("{cron}/{name}")) {
                left_out.push(name);
            }
        }
        left_out.sort();
        assert_eq!(left_out, LEFT_OUT, "neither listed nor left out");
    }

    /// An answer of [`Reading`] that found `path`.
    fn found(path: &str) -> Result<Option<String>, String> {
        Ok(Some(path.to_string()))
    }

    #[test]
    fn what_the_files_hold_only_ever_adds_a_job() {
        let kernel = || decided(&["crates/kernel/src/a.rs"]);
        let nothing = Reading {
            profile_code: || Ok(None),
            harness_test: || Ok(None),
        };
        assert_eq!(kernel().after_reading(nothing), kernel());
        // Code that differs by profile builds the image, and no harness.
        let d = kernel().after_reading(Reading {
            profile_code: || found("crates/kernel/src/a.rs"),
            harness_test: || Ok(None),
        });
        assert!(d.release_image.run && !d.harness.run, "{d:?}");
        assert!(
            d.release_image.why.contains("`crates/kernel/src/a.rs`"),
            "{d:?}"
        );
        // A harness test the Flake gate selects runs the harness alone.
        let d = kernel().after_reading(Reading {
            profile_code: || Ok(None),
            harness_test: || found("tokenizer_parity"),
        });
        assert!(!d.release_image.run && d.harness.run, "{d:?}");
        assert!(d.harness.why.contains("`tokenizer_parity`"), "{d:?}");
        // What cannot be read runs both, and says why in plain characters.
        let d = kernel().after_reading(Reading {
            profile_code: || Err("git\n::error::x".to_string()),
            harness_test: || Err("git\n::error::x".to_string()),
        });
        assert!(d.release_image.run && d.harness.run, "{d:?}");
        for why in [&d.release_image.why, &d.harness.why] {
            assert!(
                why.contains("git") && !why.contains("::") && !why.contains('\n'),
                "{why}"
            );
        }
        // What a path asked for stays, with its reason, and nothing is read for it.
        let d = decided(&["Cargo.lock"]);
        assert_eq!(
            d.clone().after_reading(Reading {
                profile_code: || panic!("read for an image the path asked for"),
                harness_test: || panic!("read for a harness the path asked for"),
            }),
            d
        );
        // Each on its own: this path asks for the harness and not for the image.
        let d = decided(&["crates/search-index/src/codec.rs"]);
        assert!(d.harness.run && !d.release_image.run, "{d:?}");
        let d = d.after_reading(Reading {
            profile_code: || found("a.rs"),
            harness_test: || panic!("read for a harness the path asked for"),
        });
        assert!(d.release_image.run, "{d:?}");
    }

    #[test]
    fn the_second_pass_is_told_without_reading_the_files() {
        let files = ["crates/kernel/src/a.rs".to_string()];
        let d = decide_reading(
            Ok(&files),
            &themes(),
            true,
            Reading {
                profile_code: || panic!("read for a shard"),
                harness_test: || panic!("read for a shard"),
            },
        );
        assert!(!d.second_pass.run, "{d:?}");
        let d = decide_reading(
            Ok(&files),
            &themes(),
            false,
            Reading {
                profile_code: || found("a.rs"),
                harness_test: || found("a"),
            },
        );
        assert!(d.release_image.run && d.harness.run, "{d:?}");
    }

    #[test]
    fn a_rust_file_that_names_debug_assertions_is_code_that_differs_by_profile() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let write = |name: &str, text: &str| {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        let differs = "#[cfg(debug_assertions)]\nfn a() {}\n";
        write("crates/k/src/now.rs", "fn a() {}\n");
        write("crates/k/src/before.rs", differs);
        write("crates/k/src/gone.rs", differs);
        write("crates/k/src/never.rs", "fn a() { debug_assert!(true); }\n");
        write("crates/k/src/tests/odd \u{e9}.rs", differs);
        write("crates/k/tests/a.rs", differs);
        write("crates/k/notes.md", differs);
        git(root, &["init", "-q", "-b", "main"]);
        git(root, &["add", "."]);
        git(root, &["commit", "-q", "-m", "base"]);
        write("crates/k/src/now.rs", differs);
        write("crates/k/src/before.rs", "fn a() {}\n");
        std::fs::remove_file(root.join("crates/k/src/gone.rs")).unwrap();
        git(root, &["add", "-A"]);
        git(root, &["commit", "-q", "-m", "change"]);
        let first = |path: &str| {
            let files = ["docs/a.md".to_string(), path.to_string()];
            profile_code(root, &files, &["HEAD^1", "HEAD"]).unwrap()
        };
        for path in [
            "crates/k/src/now.rs",
            // On the base alone: what was one profile's is now both's.
            "crates/k/src/before.rs",
            "crates/k/src/gone.rs",
            "crates/k/src/tests/odd \u{e9}.rs",
        ] {
            assert_eq!(first(path).as_deref(), Some(path), "{path}");
        }
        for path in [
            "crates/k/src/never.rs",
            "crates/k/tests/a.rs",
            "crates/k/notes.md",
            "crates/k/src/absent.rs",
        ] {
            assert_eq!(first(path), None, "{path}");
        }
        // No file of a tree naming it is an answer; no such tree is none.
        git(root, &["rm", "-q", "-r", "crates"]);
        git(root, &["commit", "-q", "--allow-empty", "-m", "none"]);
        let files = ["crates/k/src/now.rs".to_string()];
        assert_eq!(profile_code(root, &files, &["HEAD"]), Ok(None));
        assert!(profile_code(root, &files, &["no-such-tree"]).is_err());
    }

    /// A checkout with a harness beside a shared helper, and the harness test
    /// the Flake gate selects for the change `edit` makes.
    fn harness_test_after(edit: fn(&dyn Fn(&str, &str))) -> Option<String> {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let write = |name: &str, text: &str| {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(
            "Cargo.toml",
            "[workspace]\nmembers = [\"crates/kernel-test-common\"]\n\
             exclude = [\"crates/pagefind-harness\"]\n",
        );
        for name in ["kernel-test-common", "pagefind-harness"] {
            write(
                &format!("crates/{name}/Cargo.toml"),
                &format!("[package]\nname = \"{name}\"\n"),
            );
        }
        let helpers = "pub fn report() {\n    a();\n}\n\npub fn unused() {\n    a();\n}\n";
        write("crates/kernel-test-common/src/lib.rs", helpers);
        write(
            "crates/pagefind-harness/tests/parity.rs",
            "#[test]\nfn one() {\n    report();\n}\n",
        );
        write("crates/pagefind-harness/src/lib.rs", "pub fn a() {}\n");
        git(root, &["init", "-q", "-b", "main"]);
        git(root, &["add", "."]);
        git(root, &["commit", "-q", "-m", "base"]);
        edit(&write);
        git(root, &["add", "-A"]);
        git(root, &["commit", "-q", "-m", "change"]);
        selected_harness_test(root, "HEAD^1").unwrap()
    }

    #[test]
    fn a_harness_test_the_flake_gate_selects_is_found_whatever_changed() {
        const HELPERS: &str = "crates/kernel-test-common/src/lib.rs";
        // By a word the test shares with a helper: no path of the harness.
        let by_word = harness_test_after(|write| {
            write(
                HELPERS,
                "pub fn report() {\n    b();\n}\n\npub fn unused() {\n    a();\n}\n",
            );
        });
        assert_eq!(by_word.as_deref(), Some("parity"));
        let own = harness_test_after(|write| {
            write(
                "crates/pagefind-harness/tests/parity.rs",
                "#[test]\nfn one() {\n    report();\n    report();\n}\n",
            );
        });
        assert_eq!(own.as_deref(), Some("parity"));
        let other = harness_test_after(|write| {
            write(
                HELPERS,
                "pub fn report() {\n    a();\n}\n\npub fn unused() {\n    b();\n}\n",
            );
        });
        assert_eq!(other, None);
        let dir = tempfile::tempdir().unwrap();
        assert!(selected_harness_test(dir.path(), "HEAD^1").is_err());
    }

    #[test]
    fn the_release_build_is_left_to_main_and_says_so() {
        let plain = release_build("pull_request", &decided(&["crates/kernel/src/state.rs"]));
        assert!(!plain.run && plain.why.contains("`main`"), "{plain:?}");
        assert!(plain.why.contains("nothing here compiles"), "{plain:?}");
        let image = release_build("pull_request", &decided(&["Cargo.lock"]));
        assert!(
            !image.run && image.why.contains("Cluster image"),
            "{image:?}"
        );
        let docs = ["docs/groups.md".to_string()];
        for event in ["push", "workflow_dispatch"] {
            assert!(release_build(event, &decide(event, Ok(&docs), &themes())).run);
        }
    }

    /// Leaving `Build` to `main` rests on this: no job waits for it, it hands
    /// nothing on, and the plugins it builds are those Build tests builds, by
    /// the same script (scripts/ci-check-plugin-build-parity.sh holds that job
    /// to it).
    #[test]
    fn nothing_reads_what_the_release_build_makes() {
        let root = crate::paths::repo_root();
        let job = code_of(&job_text(&root, "build"));
        let runs: Vec<&str> = job
            .lines()
            .filter_map(|l| l.trim_start().strip_prefix("run: "))
            .collect();
        let plugins = "./scripts/ci-build-plugins.sh";
        assert_eq!(runs, ["cargo build -p trovato-kernel --release", plugins]);
        for word in ["upload-artifact", "actions/cache", "outputs:", "shared-key"] {
            assert!(!job.contains(word), "{word}");
        }
        assert!(job_text(&root, "build-tests").contains(&format!("run: {plugins}")));
        let workflow = std::fs::read_to_string(root.join(".github/workflows/ci.yml")).unwrap();
        for line in code_of(&workflow).lines() {
            let line = line.trim();
            assert!(!line.contains("needs.build."), "{line}");
            assert_ne!(line, "- build");
            if let Some(needs) = line.strip_prefix("needs:") {
                let mut names = needs.split(|c: char| " [],".contains(c));
                assert!(!names.any(|n| n == "build"), "{line}");
            }
        }
    }
}
