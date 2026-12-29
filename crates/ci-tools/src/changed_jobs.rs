//! Whether a CI run needs the Coverage job, the Theme accessibility checks
//! (B575bv) and a release image of its own (B575by).
//!
//! All three ran on every pull request, whatever it changed: the first two
//! took about half of a run's job minutes, and the image 19 to 27 minutes of
//! the Cluster job. The `changes` job of `ci.yml` asks this module once,
//! and the jobs read its answers. Every other job runs as
//! before, and no other event skips any of them for what changed.
//!
//! The rules fail in different directions, on purpose:
//!
//! * Coverage runs only when a changed path is one that can break the Coverage
//!   job itself ([`breaks_coverage`]): the tests it runs also run in the Test
//!   shards, on every pull request.
//! * The theme checks are skipped only when every changed path is one proven
//!   unable to reach them ([`cannot_change_a_theme`]). A path nobody listed
//!   runs them.
//! * The release `Dockerfile` is built only when a changed path is one the
//!   image build, or the job that tests the image, reads specially
//!   ([`needs_release_image`]). Otherwise the Cluster job tests the kernel and
//!   the plugins the run built anyway, in the same runtime stage: it runs on
//!   every pull request either way, and `main` always builds the real image.
//!
//! A list of changed files that cannot be read, is empty or is cut short
//! answers yes to all three.

use std::path::Path;

use crate::flake_gate::select::git_command;

/// One answer: whether the jobs run, and why, for the job summary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    /// Whether the jobs run.
    pub run: bool,
    /// The reason, a phrase that names the path that decided where one did.
    pub why: String,
}

/// The answers for one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    /// Whether the Coverage shards run.
    pub coverage: Answer,
    /// Whether the Theme accessibility checks run.
    pub themes: Answer,
    /// Whether the release image is built, for the Cluster job to test.
    pub release_image: Answer,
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

/// Directories the release image's build or the Cluster job reads specially:
/// Cargo's settings, the workflows, the scripts either runs (all of `scripts/`,
/// so a script one of them calls counts too), what the compose files mount, and
/// these tools, which hold this rule.
const RELEASE_IMAGE_DIRS: &[&str] = &[
    ".cargo/",
    ".github/",
    "crates/ci-tools/",
    "deploy/aws/scripts/",
    "docker/",
    "scripts/",
    "tests/theme-a11y/scripts/",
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
        || RELEASE_IMAGE_NAMES.contains(&name)
}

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

/// The answers for a run on `event` that changes `files`, or `Err` with the
/// reason the list could not be read.
pub fn decide(event: &str, files: Result<&[String], &str>) -> Decision {
    let all = |why: String| {
        let answer = Answer { run: true, why };
        Decision {
            coverage: answer.clone(),
            themes: answer.clone(),
            release_image: answer,
        }
    };
    if event != "pull_request" {
        return all(format!("a {event} run skips nothing for what changed"));
    }
    let files = match files {
        Ok([]) => return all("the list of changed files is empty".to_string()),
        Ok(files) => files,
        Err(why) => return all(format!("the changed files could not be read: {why}")),
    };
    let coverage = match files.iter().find(|f| breaks_coverage(f)) {
        Some(f) => Answer {
            run: true,
            why: format!("`{}` can break the Coverage job", shown(f)),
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
            why: format!(
                "`{}` is not on the list of paths that cannot change a theme",
                shown(f)
            ),
        },
        None => Answer {
            run: false,
            why: "every changed file is on the list of paths that cannot change a theme; the \
                  checks run on `main`"
                .to_string(),
        },
    };
    let release_image = match files.iter().find(|f| needs_release_image(f)) {
        Some(f) => Answer {
            run: true,
            why: format!(
                "the image build or the Cluster job reads `{}` specially",
                shown(f)
            ),
        },
        None => Answer {
            run: false,
            why: "nothing changed is read specially by the image build; the Cluster job tests \
                  the kernel and plugins this run built, and `main` builds the release image"
                .to_string(),
        },
    };
    Decision {
        coverage,
        themes,
        release_image,
    }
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

    /// Whether a pull request that changes `files` builds the release image.
    fn builds_the_image(files: &[&str]) -> bool {
        let files: Vec<String> = files.iter().map(|f| (*f).to_string()).collect();
        decide("pull_request", Ok(&files)).release_image.run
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
            "scripts-old/a.sh",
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
            "deploy/aws/scripts/test-restore-drill.sh",
            "tests/theme-a11y/scripts/unpack-kernel.sh",
            "crates/ci-tools/src/changed_jobs.rs",
        ] {
            assert!(builds_the_image(&[path]), "{path}");
            // Among ordinary paths too, and the reason names it.
            let files = ["crates/kernel/src/state.rs".to_string(), path.to_string()];
            let answer = decide("pull_request", Ok(&files)).release_image;
            assert!(answer.run && answer.why.contains(path), "{answer:?}");
        }
    }

    #[test]
    fn a_list_that_is_empty_unreadable_or_cut_short_builds_the_release_image() {
        assert!(builds_the_image(&[]));
        assert!(decide("pull_request", Err("git failed")).release_image.run);
        let short = paths_of(b"docs/a.md\0", 2).unwrap_err();
        assert!(decide("pull_request", Err(&short)).release_image.run);
    }

    #[test]
    fn every_other_event_builds_the_release_image() {
        let docs = ["docs/groups.md".to_string()];
        for event in ["push", "workflow_dispatch", "schedule", ""] {
            assert!(decide(event, Ok(&docs)).release_image.run, "{event}");
        }
    }

    /// Every script the two cluster jobs or the `Dockerfile` run is one whose
    /// change builds the release image.
    #[test]
    fn every_script_of_the_cluster_jobs_and_the_dockerfile_is_on_the_list() {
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
        let scripts: Vec<&str> = text
            .lines()
            .filter(|l| !l.trim_start().starts_with('#'))
            .flat_map(|l| l.split(|c: char| c.is_whitespace() || "\"';()".contains(c)))
            .map(|w| w.trim_start_matches("./"))
            .filter(|w| w.contains("scripts/") && (w.ends_with(".sh") || w.ends_with(".pl")))
            .collect();
        for expected in [
            "scripts/ci-check-image-contents.sh",
            "scripts/docker-recipe-manifests.pl",
            "deploy/aws/scripts/test-restore-drill.sh",
        ] {
            assert!(scripts.contains(&expected), "{expected}: {scripts:?}");
        }
        for script in scripts {
            assert!(needs_release_image(script), "{script}");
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
            let d = decide("pull_request", Ok(&[path]));
            for why in [&d.coverage.why, &d.themes.why, &d.release_image.why] {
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
}
