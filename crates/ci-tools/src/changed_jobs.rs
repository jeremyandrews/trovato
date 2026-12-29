//! Whether a CI run needs the Coverage job and the Theme accessibility checks
//! (B575bv).
//!
//! Both ran on every pull request, whatever it changed, and took about half of
//! a run's job minutes. The `changes` job of `ci.yml` asks this module once,
//! and the two groups of jobs read its answers. Every other job runs as
//! before, and every event but a pull request runs both.
//!
//! The two rules fail in opposite directions, on purpose:
//!
//! * Coverage runs only when a changed path is one that can break the Coverage
//!   job itself ([`breaks_coverage`]): the tests it runs also run in the Test
//!   shards, on every pull request.
//! * The theme checks are skipped only when every changed path is one proven
//!   unable to reach them ([`cannot_change_a_theme`]). A path nobody listed
//!   runs them.
//!
//! A list of changed files that cannot be read, is empty or is cut short
//! answers yes to both.

use std::path::Path;
use std::process::Command;

/// One answer: whether the jobs run, and why, for the job summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// Whether the jobs run.
    pub run: bool,
    /// The reason, a phrase that names the path that decided where one did.
    pub why: String,
}

/// The two answers for one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// Whether the Coverage shards run.
    pub coverage: Answer,
    /// Whether the Theme accessibility checks run.
    pub themes: Answer,
}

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

/// Directories proven unable to change a theme's demo site or its checks. The
/// evidence for each is in `docs/testing-ci.md`, "What a pull request may
/// skip"; add one only with evidence of the same kind.
const NO_THEME_DIRS: &[&str] = &[
    "changelog.d/",
    "crates/kernel-test-common/src/",
    "deploy/",
    "docs/",
    "verification/",
];

/// Whether a change to `path` can break the Coverage job itself, rather than
/// a test, which the Test shards run too.
pub fn breaks_coverage(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    COVERAGE_DIRS.iter().any(|dir| path.starts_with(dir)) || COVERAGE_NAMES.contains(&name)
}

/// Whether a change to `path` is proven unable to change a theme's demo site
/// or its checks.
pub fn cannot_change_a_theme(path: &str) -> bool {
    if NO_THEME_DIRS.iter().any(|dir| path.starts_with(dir)) {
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
        // A plugin's Rust code: the theme sites run no compiled plugin. The
        // rest of a plugin's directory (its manifest, templates, stylesheets
        // and migrations) is read by a kernel that finds it on disk.
        ["plugins", _, "src", _, ..] => true,
        _ => false,
    }
}

/// The answers for a run on `event` that changes `files`, or `Err` with the
/// reason the list could not be read.
pub fn decide(event: &str, files: Result<&[String], &str>) -> Decision {
    let both = |why: String| {
        let answer = Answer { run: true, why };
        Decision {
            coverage: answer.clone(),
            themes: answer,
        }
    };
    if event != "pull_request" {
        return both(format!("a {event} run runs everything"));
    }
    let files = match files {
        Ok([]) => return both("the list of changed files is empty".to_string()),
        Ok(files) => files,
        Err(why) => return both(format!("the changed files could not be read: {why}")),
    };
    let coverage = match files.iter().find(|f| breaks_coverage(f)) {
        Some(f) => Answer {
            run: true,
            why: format!("`{f}` can break the Coverage job"),
        },
        None => Answer {
            run: false,
            why: "nothing changed can break the Coverage job itself; the Test shards run every \
                  test, and Coverage runs on `main`"
                .to_string(),
        },
    };
    let themes = match files.iter().find(|f| !cannot_change_a_theme(f)) {
        Some(f) => Answer {
            run: true,
            why: format!("`{f}` is not on the list of paths that cannot change a theme"),
        },
        None => Answer {
            run: false,
            why: "every changed file is on the list of paths that cannot change a theme; the \
                  checks run on `main`"
                .to_string(),
        },
    };
    Decision { coverage, themes }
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
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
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

    /// (coverage, themes) for a pull request that changes `files`.
    fn answers(files: &[&str]) -> (bool, bool) {
        let files: Vec<String> = files.iter().map(|f| (*f).to_string()).collect();
        let d = decide("pull_request", Ok(&files));
        (d.coverage.run, d.themes.run)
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
        let d = decide("pull_request", Ok(&mixed.map(String::from)));
        assert!(d.themes.why.contains("`static/js/a.js`"), "{d:?}");
        assert_eq!(answers(&["docs/groups.md", "scripts/a.sh"]), (true, true));
    }

    #[test]
    fn an_empty_or_an_unreadable_list_runs_both() {
        assert_eq!(answers(&[]), (true, true));
        let d = decide("pull_request", Err("git failed"));
        assert!(d.coverage.run && d.themes.run);
        assert!(d.themes.why.contains("git failed"), "{d:?}");
    }

    #[test]
    fn every_other_event_runs_both_whatever_changed() {
        let docs = ["docs/groups.md".to_string()];
        for event in ["push", "workflow_dispatch", "schedule", ""] {
            let d = decide(event, Ok(&docs));
            assert!(d.coverage.run && d.themes.run, "{event}");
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
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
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

    /// The rule for a plugin's code holds while the theme sites run no
    /// compiled plugin. If this fails, a theme job builds, unpacks or enables
    /// one: take `plugins/*/src/` off the list, or list the plugins it uses.
    #[test]
    fn the_theme_sites_run_no_compiled_plugin() {
        let root = crate::paths::repo_root();
        let workflow = std::fs::read_to_string(root.join(".github/workflows/ci.yml")).unwrap();
        let start = workflow
            .find("\n  theme-a11y:\n")
            .expect("the theme-a11y job");
        let job = &workflow[start..];
        let job = &job[..job.find("\n  theme-a11y-all:\n").expect("the job after it")];
        let seed =
            std::fs::read_to_string(root.join("tests/theme-a11y/scripts/seed-site.sh")).unwrap();
        for (name, text) in [("theme-a11y", job), ("seed-site.sh", seed.as_str())] {
            for word in ["wasm", "plugin"] {
                assert!(!text.contains(word), "{name} mentions {word}");
            }
        }
    }
}
