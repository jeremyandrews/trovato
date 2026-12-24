//! The files most pull requests share, and what a pull request may do to
//! them (B625). A warning, never a failure.
//!
//! `AGENTS.md`, section "When you merge `main`", tells an agent what to do
//! with each file that conflicts when it merges `main`. Two of those rules
//! can be checked from a pull request's diff:
//!
//! * a **bot owned** file ([`BOT_OWNED`]) is written by a workflow from
//!   `main`'s runs and by nothing else, so a pull request that changes it by
//!   hand (or resolves a conflict in it by hand) gets a warning naming the
//!   file and the one command that undoes it. The workflow's own refresh, on
//!   its own branch or in commits it authored, gets none. Branch name and
//!   author email are what a pull request says of itself: the check catches
//!   a mistake, not someone who sets out to avoid a warning, and that is
//!   enough for a warning that blocks nothing.
//! * a **generated** file ([`GENERATED`]) is what its command writes. Every
//!   one listed here already has a test that fails when it no longer matches
//!   its command ([`Generated::guard`]), so this check only prints the
//!   command beside a change to one, as a reminder, and warns about nothing.
//!   A generated file with no such test would need a comparison here.
//!
//! The diff is the merge base of the base and `HEAD` against `HEAD`, as in
//! `scripts/changelog-check.sh`, which calls this check: a branch answers for
//! what it changed, not for what landed on `main` while it was open, so a
//! refresh merged in from `main` is not the branch's change.

use std::path::Path;
use std::process::Command;

/// A file a workflow owns.
#[derive(Debug, Clone, Copy)]
pub struct BotOwned {
    /// The file, relative to the repository root.
    pub path: &'static str,
    /// The workflow that writes it.
    pub workflow: &'static str,
    /// The branch the workflow pushes its refresh to, exactly: a branch whose
    /// name only begins with it is any other branch.
    pub branch: &'static str,
    /// The author email of the workflow's commits.
    pub author_email: &'static str,
}

/// The files a workflow owns. A pull request never edits one by hand.
pub const BOT_OWNED: &[BotOwned] = &[BotOwned {
    path: ".config/ci-test-weights.txt",
    workflow: ".github/workflows/refresh-weights.yml",
    branch: "ci/refresh-weights",
    author_email: "41898282+github-actions[bot]@users.noreply.github.com",
}];

/// A file, a directory (ending in `/`) or a block of a file that a command
/// writes.
#[derive(Debug, Clone, Copy)]
pub struct Generated {
    /// The file or directory, relative to the repository root.
    pub path: &'static str,
    /// The command that writes it, run from the repository root.
    pub command: &'static str,
    /// The test or CI step that already fails when it does not match.
    pub guard: &'static str,
}

/// The generated files a pull request often changes. Each has a guard, which
/// is why the check compares none of them itself.
pub const GENERATED: &[Generated] = &[
    Generated {
        path: "AGENTS.md",
        command: "UPDATE_AGENT_GUIDE=1 cargo test -p trovato-kernel --test agent_guide_test",
        guard: "agent_guide_test (the facts block)",
    },
    Generated {
        path: "crates/kernel/tests/fixtures/performance_counts/",
        command: "TROVATO_BLESS_COUNTS=1 cargo test -p trovato-kernel --test performance_test -- --test-threads=1",
        guard: "performance_test",
    },
    Generated {
        path: "crates/kernel/tests/fixtures/stock_gather_sql.txt",
        command: "UPDATE_GOLDEN=1 cargo test -p trovato-kernel --test gather_stock_sql_test",
        guard: "gather_stock_sql_test",
    },
    Generated {
        path: "docs/design/tools-coverage.md",
        command: "UPDATE_TOOLS_COVERAGE=1 cargo test -p trovato-kernel --test tools_coverage_test",
        guard: "tools_coverage_test (the generated block)",
    },
    Generated {
        path: "Cargo.lock",
        command: "cargo update --workspace",
        guard: "every CI build runs with --locked",
    },
];

/// Whether `changed` (a path from `git diff --name-only`) is `path`, or lies
/// under it when `path` is a directory.
fn covers(path: &str, changed: &str) -> bool {
    if path.ends_with('/') {
        changed.starts_with(path)
    } else {
        changed == path
    }
}

/// The warning for a bot owned file changed by hand.
pub fn hand_edit_warning(file: &BotOwned) -> String {
    format!(
        "{path} is owned by {workflow}, which refreshes it from main's runs; a pull request \
         does not edit it, and a merge conflict in it is resolved with main's version: \
         git checkout origin/main -- {path} (AGENTS.md, \"When you merge main\").",
        path = file.path,
        workflow = file.workflow,
    )
}

fn git(root: &Path, args: &[&str]) -> std::io::Result<std::process::Output> {
    Command::new("git").arg("-C").arg(root).args(args).output()
}

/// What git printed, or why it failed.
fn git_text(root: &Path, args: &[&str]) -> Result<String, String> {
    let out = git(root, args).map_err(|e| format!("git {}: {e}", args.join(" ")))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

/// What the check found.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Findings {
    /// Warnings: a bot owned file changed by hand.
    pub warnings: Vec<String>,
    /// Plain notes: what was changed and is fine, and the command beside a
    /// changed generated file.
    pub notes: Vec<String>,
}

/// Checks `HEAD` of the repository at `root` against `base` (default
/// `origin/main`), with `branch` the pull request's head branch when known.
/// An `Err` says why the check could not run; the caller warns and goes on.
pub fn check(root: &Path, base: Option<&str>, branch: Option<&str>) -> Result<Findings, String> {
    let base = base.filter(|b| !b.is_empty()).unwrap_or("origin/main");
    let merge_base = git_text(root, &["merge-base", base, "HEAD"])?;
    let merge_base = merge_base.trim();
    // No rename detection: a renamed file is its old path deleted and its new
    // one added, and both are changes to the file at its old path.
    let changed = git_text(
        root,
        &["diff", "--name-only", "--no-renames", merge_base, "HEAD"],
    )?;
    let range = format!("{merge_base}..HEAD");
    let mut found = Findings::default();

    for file in BOT_OWNED {
        if !changed.lines().any(|c| covers(file.path, c)) {
            continue;
        }
        if branch == Some(file.branch) {
            found.notes.push(format!(
                "{}: changed on {}'s branch {}, as it should be",
                file.path, file.workflow, file.branch
            ));
            continue;
        }
        // The commits that changed it since the merge base. A merge commit
        // that resolved a conflict in it by hand is listed (it matches
        // neither parent), and is authored by whoever merged.
        let authors = git_text(root, &["log", "--format=%ae", &range, "--", file.path])?;
        let authors: Vec<&str> = authors.lines().filter(|l| !l.is_empty()).collect();
        if !authors.is_empty() && authors.iter().all(|a| *a == file.author_email) {
            found.notes.push(format!(
                "{}: changed only by {}'s commits",
                file.path, file.workflow
            ));
        } else {
            found.warnings.push(hand_edit_warning(file));
        }
    }

    for file in GENERATED {
        if changed.lines().any(|c| covers(file.path, c)) {
            found.notes.push(format!(
                "{}: generated, held to its command by {}. On a merge conflict take main's \
                 version, then run: {}",
                file.path, file.guard, file.command
            ));
        }
    }
    Ok(found)
}

/// Runs the check and prints it: each warning as a GitHub Actions warning
/// annotation, each note as a plain line. Always 0: the check warns, it never
/// fails a job, not even when it cannot run.
pub fn run(
    root: &Path,
    base: Option<&str>,
    branch: Option<&str>,
    out: &mut impl std::io::Write,
) -> std::io::Result<i32> {
    match check(root, base, branch) {
        Ok(found) => {
            for note in &found.notes {
                writeln!(out, "ci-check-shared-files: {note}")?;
            }
            for warning in &found.warnings {
                writeln!(out, "{}", crate::warning_line(warning))?;
            }
            if found.warnings.is_empty() {
                writeln!(
                    out,
                    "ci-check-shared-files: no bot owned file changed by hand"
                )?;
            }
        }
        Err(why) => writeln!(
            out,
            "{}",
            crate::warning_line(&format!(
                "ci-check-shared-files could not run, so nothing was checked: {why}"
            ))
        )?,
    }
    Ok(0)
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // a test fails by panicking
mod tests {
    use super::*;

    const WEIGHTS: &str = ".config/ci-test-weights.txt";
    const BOT: (&str, &str) = (
        "github-actions[bot]",
        "41898282+github-actions[bot]@users.noreply.github.com",
    );
    const PERSON: (&str, &str) = ("Someone", "someone@example.com");

    fn sh(root: &Path, who: (&str, &str), args: &[&str]) {
        let out = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["-c", &format!("user.name={}", who.0)])
            .args(["-c", &format!("user.email={}", who.1)])
            .args(["-c", "commit.gpgsign=false"])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}: {out:?}");
    }

    fn write(root: &Path, path: &str, text: &str) {
        let file = root.join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(file, text).unwrap();
    }

    fn commit(root: &Path, who: (&str, &str), path: &str, text: &str) {
        write(root, path, text);
        sh(root, who, &["add", "-A"]);
        sh(root, who, &["commit", "-q", "-m", path]);
    }

    /// A repository whose `main` holds the weights and a README, with HEAD on
    /// a new branch `feature` cut from it.
    fn repo() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        sh(root, PERSON, &["init", "-q", "-b", "main"]);
        commit(root, PERSON, WEIGHTS, "a 10\nb 20\n");
        commit(root, PERSON, "README", "x\n");
        sh(root, PERSON, &["switch", "-q", "-c", "feature"]);
        dir
    }

    fn printed(root: &Path, branch: Option<&str>) -> (i32, String) {
        let mut out = Vec::new();
        let code = run(root, Some("main"), branch, &mut out).unwrap();
        (code, String::from_utf8(out).unwrap())
    }

    #[test]
    fn a_hand_edited_weights_file_warns_and_exits_0() {
        let dir = repo();
        let root = dir.path();
        commit(root, PERSON, WEIGHTS, "a 10\nb 25\n");
        let (code, out) = printed(root, Some("feature"));
        assert_eq!(code, 0, "{out}");
        assert!(
            out.contains(&format!("::warning::{WEIGHTS} is owned by")),
            "{out}"
        );
        assert!(
            out.contains(&format!("git checkout origin/main -- {WEIGHTS}")),
            "{out}"
        );
    }

    #[test]
    fn the_bots_refresh_does_not_warn() {
        let dir = repo();
        let root = dir.path();
        sh(
            root,
            PERSON,
            &["switch", "-q", "-c", "ci/refresh-weights", "main"],
        );
        commit(root, BOT, WEIGHTS, "a 11\nb 19\n");
        // On its own branch, and by its authorship on any other.
        for branch in [Some("ci/refresh-weights"), Some("renamed"), None] {
            let (code, out) = printed(root, branch);
            assert_eq!(code, 0, "{out}");
            assert!(!out.contains("::warning::"), "{branch:?}: {out}");
            assert!(out.contains("no bot owned file changed by hand"), "{out}");
        }
    }

    #[test]
    fn a_refresh_merged_in_from_main_is_not_the_branchs_change() {
        let dir = repo();
        let root = dir.path();
        commit(root, PERSON, "src.rs", "fn a() {}\n");
        sh(root, PERSON, &["switch", "-q", "main"]);
        commit(root, BOT, WEIGHTS, "a 11\nb 19\n");
        sh(root, PERSON, &["switch", "-q", "feature"]);
        sh(root, PERSON, &["merge", "-q", "--no-edit", "main"]);
        let (code, out) = printed(root, Some("feature"));
        assert_eq!(code, 0, "{out}");
        assert!(!out.contains("::warning::"), "{out}");
    }

    #[test]
    fn a_conflict_resolved_by_hand_in_a_merge_warns() {
        let dir = repo();
        let root = dir.path();
        commit(root, PERSON, WEIGHTS, "a 10\nb 30\n");
        sh(root, PERSON, &["switch", "-q", "main"]);
        commit(root, BOT, WEIGHTS, "a 11\nb 19\n");
        sh(root, PERSON, &["switch", "-q", "feature"]);
        // The conflict, resolved by combining both sides.
        // With the test's identity, as every git call here: a runner has no
        // global one, and without it git refuses to start the merge at all.
        let merge = Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["-c", &format!("user.name={}", PERSON.0)])
            .args(["-c", &format!("user.email={}", PERSON.1)])
            .args(["merge", "-q", "--no-edit", "main"])
            .output()
            .unwrap();
        assert!(
            !merge.status.success(),
            "the merge must conflict: {merge:?}"
        );
        assert!(
            root.join(".git/MERGE_HEAD").is_file(),
            "the merge must stop on the conflict, not fail to start: {merge:?}"
        );
        write(root, WEIGHTS, "a 11\nb 30\n");
        sh(root, PERSON, &["add", WEIGHTS]);
        sh(
            root,
            PERSON,
            &["commit", "-q", "-m", "merge main, weights resolved by hand"],
        );
        let (code, out) = printed(root, Some("feature"));
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("::warning::"), "{out}");

        // Taking main's version leaves nothing to warn about.
        sh(root, PERSON, &["checkout", "main", "--", WEIGHTS]);
        sh(root, PERSON, &["commit", "-q", "-m", "take main's weights"]);
        let (_, out) = printed(root, Some("feature"));
        assert!(!out.contains("::warning::"), "{out}");
    }

    #[test]
    fn a_changed_generated_file_prints_its_command_and_no_warning() {
        let dir = repo();
        let root = dir.path();
        commit(
            root,
            PERSON,
            "crates/kernel/tests/fixtures/performance_counts/front.anonymous.cold.toml",
            "x = 1\n",
        );
        let (code, out) = printed(root, Some("feature"));
        assert_eq!(code, 0, "{out}");
        assert!(!out.contains("::warning::"), "{out}");
        assert!(out.contains("TROVATO_BLESS_COUNTS=1 cargo test"), "{out}");
    }

    #[test]
    fn a_check_that_cannot_run_still_exits_0() {
        let dir = repo();
        let mut out = Vec::new();
        let code = run(dir.path(), Some("no-such-ref"), None, &mut out).unwrap();
        let out = String::from_utf8(out).unwrap();
        assert_eq!(code, 0, "{out}");
        assert!(
            out.contains("::warning::ci-check-shared-files could not run"),
            "{out}"
        );
    }

    /// What AGENTS.md's merge section says against this module: each bot
    /// owned file is a bot owned row, and each generated file's row is a
    /// generated row that names that file's own command.
    fn table_problems(guide: &str) -> Vec<String> {
        let Some(section) = guide
            .split("## When you merge `main`")
            .nth(1)
            .and_then(|s| s.split("\n## ").next())
        else {
            return vec!["AGENTS.md has no section \"When you merge `main`\"".to_string()];
        };
        let row = |path: &str| {
            section
                .lines()
                .find(|l| l.starts_with('|') && l.contains(&format!("`{path}`")))
        };
        let mut problems = Vec::new();
        for file in BOT_OWNED {
            match row(file.path) {
                Some(r) if r.contains("bot owned") => {}
                Some(r) => problems.push(format!("not a bot owned row: {r}")),
                None => problems.push(format!("no row for `{}`", file.path)),
            }
        }
        for file in GENERATED {
            match row(file.path) {
                Some(r) if r.contains("generated") && r.contains(file.command) => {}
                Some(r) => problems.push(format!(
                    "the row for {} must be generated and name `{}`: {r}",
                    file.path, file.command
                )),
                None => problems.push(format!("no row for `{}`", file.path)),
            }
        }
        problems
    }

    fn agents_md() -> String {
        std::fs::read_to_string(crate::paths::repo_root().join("AGENTS.md")).unwrap()
    }

    /// The table in AGENTS.md says what this module says.
    #[test]
    fn agents_md_states_the_same_rules() {
        let problems = table_problems(&agents_md());
        assert!(problems.is_empty(), "{problems:#?}");
    }

    /// Two generated rows that trade commands are caught, though each
    /// command is still named somewhere in the section.
    #[test]
    fn a_row_with_another_files_command_is_caught() {
        let a = GENERATED[2].command;
        let b = GENERATED[3].command;
        let swapped = agents_md()
            .replace(a, "\u{0}")
            .replace(b, a)
            .replace('\u{0}', b);
        let problems = table_problems(&swapped);
        assert_eq!(problems.len(), 2, "{problems:#?}");
        assert!(problems[0].contains(GENERATED[2].path), "{problems:#?}");
        assert!(problems[1].contains(GENERATED[3].path), "{problems:#?}");
    }

    /// The paths `scripts/changelog-check.sh` looks for before it builds this
    /// check are the paths this module lists, so a change to one of them is
    /// never skipped.
    #[test]
    fn the_scripts_prefilter_lists_every_path() {
        let script =
            std::fs::read_to_string(crate::paths::repo_root().join("scripts/changelog-check.sh"))
                .unwrap();
        let listed: Vec<&str> = script
            .split("shared_paths=(\n")
            .nth(1)
            .and_then(|s| s.split("\n)").next())
            .expect("changelog-check.sh has a shared_paths=( ... ) list")
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        let ours: Vec<&str> = BOT_OWNED
            .iter()
            .map(|f| f.path)
            .chain(GENERATED.iter().map(|f| f.path))
            .collect();
        assert_eq!(listed, ours);
    }

    #[test]
    fn a_human_edit_on_a_branch_named_like_the_bots_warns() {
        let dir = repo();
        let root = dir.path();
        commit(root, PERSON, WEIGHTS, "a 10\nb 25\n");
        let (code, out) = printed(root, Some("ci/refresh-weights-fix"));
        assert_eq!(code, 0, "{out}");
        assert!(out.contains("::warning::"), "{out}");
    }

    #[test]
    fn a_renamed_weights_file_warns_with_rename_detection_on() {
        let dir = repo();
        let root = dir.path();
        sh(root, PERSON, &["config", "diff.renames", "true"]);
        sh(root, PERSON, &["mv", WEIGHTS, ".config/weights.txt"]);
        sh(root, PERSON, &["commit", "-q", "-m", "rename the weights"]);
        let (code, out) = printed(root, Some("feature"));
        assert_eq!(code, 0, "{out}");
        assert!(
            out.contains(&format!("::warning::{WEIGHTS} is owned by")),
            "{out}"
        );
    }
}
