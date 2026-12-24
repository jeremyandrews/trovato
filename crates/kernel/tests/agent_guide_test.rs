#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! The agent guide (`AGENTS.md` and the skills under `.agents/skills/`),
//! pinned so it cannot drift from the code.
//!
//! The guide is read by coding agents, not by the build, so nothing else
//! notices when it names a host function that was renamed or a script that
//! moved. These tests do:
//!
//! 1. the generated block in `AGENTS.md` is exactly what the generator
//!    (`agent_guide/mod.rs`) makes from the source today; with
//!    `UPDATE_AGENT_GUIDE=1` the same test writes it instead;
//! 2. every path, script, `trovato` subcommand, host function and tap the
//!    guide names exists;
//! 3. `trovato plugin new` writes a guide into the plugin it scaffolds, and
//!    that guide passes the same check;
//! 4. the script that finds the documentation matching a plugin's pinned SDK
//!    finds this checkout's `docs/`;
//! 5. every command the section "When you merge `main`" names would run as
//!    written: its script, flags, package, test target and variables exist.
//!
//! They read files and run `cargo metadata`, so they need no database.
//! Each file is read through `project_root().join("<literal path>")` so that
//! `scripts/ci-check-md-inputs.sh` sees it and holds the CI trigger filters
//! to it: a change to the guide alone still runs CI.

mod agent_guide;

use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

const BEGIN: &str = "<!-- BEGIN GENERATED: agent facts -->";
const END: &str = "<!-- END GENERATED: agent facts -->";

/// The skills this file checks. A skill directory not listed here fails
/// [`every_name_the_guide_uses_exists`], so a new skill cannot escape the
/// check (or the CI trigger filters).
const SKILLS: &[&str] = &["contributing-to-the-kernel", "writing-trovato-plugins"];

fn project_root() -> PathBuf {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".to_string());
    Path::new(&manifest_dir)
        .parent()
        .and_then(|p| p.parent())
        .unwrap_or(Path::new("."))
        .to_path_buf()
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()))
}

/// The guide files, each with its path relative to the repository root.
/// Literal joins, one per file, for `scripts/ci-check-md-inputs.sh`.
fn guide_files() -> Vec<(&'static str, PathBuf)> {
    vec![
        ("AGENTS.md", project_root().join("AGENTS.md")),
        (
            ".agents/skills/contributing-to-the-kernel/SKILL.md",
            project_root().join(".agents/skills/contributing-to-the-kernel/SKILL.md"),
        ),
        (
            ".agents/skills/writing-trovato-plugins/SKILL.md",
            project_root().join(".agents/skills/writing-trovato-plugins/SKILL.md"),
        ),
    ]
}

/// Removes a directory when dropped, so a failing assertion still cleans up.
struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "trovato-agent-guide-{label}-{}",
            uuid::Uuid::now_v7().simple()
        ));
        fs::create_dir_all(&dir).unwrap();
        TempDir(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// **1.1** The block between the markers is what the generator makes now.
///
/// `UPDATE_AGENT_GUIDE=1` writes it instead of comparing, so generating and
/// checking are one code path.
#[test]
fn the_generated_block_matches_the_source() {
    let root = project_root();
    let path = project_root().join("AGENTS.md");
    let text = read(&path);
    let start = text
        .find(BEGIN)
        .unwrap_or_else(|| panic!("AGENTS.md has no `{BEGIN}` line"));
    let body_start = start + BEGIN.len();
    let end = body_start
        + text[body_start..]
            .find(END)
            .unwrap_or_else(|| panic!("AGENTS.md has no `{END}` line after `{BEGIN}`"));

    let generated = agent_guide::generate(&root);
    let wanted = format!("\n{}\n", generated.trim_end());

    if std::env::var("UPDATE_AGENT_GUIDE").is_ok_and(|v| v == "1") {
        let updated = format!("{}{}{}", &text[..body_start], wanted, &text[end..]);
        if updated != text {
            fs::write(&path, updated).unwrap();
        }
        return;
    }

    let current = &text[body_start..end];
    assert!(
        current == wanted,
        "the generated block in AGENTS.md is stale; refresh it with\n  \
         UPDATE_AGENT_GUIDE=1 cargo test -p trovato-kernel --test agent_guide_test\n\
         --- in AGENTS.md ---\n{current}\n--- generated from the source ---\n{wanted}"
    );
}

/// **1.2** Every path, script, subcommand, host function and tap the guide
/// and the skills name exists.
#[test]
fn every_name_the_guide_uses_exists() {
    let root = project_root();

    // Every skill on disk is one this file reads.
    let on_disk: BTreeSet<String> = fs::read_dir(project_root().join(".agents/skills"))
        .expect("the skills directory .agents/skills exists")
        .map(|e| e.unwrap())
        .filter(|e| e.path().join("SKILL.md").is_file())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let listed: BTreeSet<String> = SKILLS.iter().map(|s| s.to_string()).collect();
    assert_eq!(
        on_disk, listed,
        "every skill under .agents/skills must be listed in SKILLS and read by guide_files()"
    );

    let mut problems = Vec::new();
    for (label, path) in guide_files() {
        let text = read(&path);
        if label.ends_with("SKILL.md") {
            let dir = Path::new(label)
                .parent()
                .and_then(Path::file_name)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            assert!(
                text.starts_with("---\n")
                    && text.contains(&format!("\nname: {dir}\n"))
                    && text.contains("\ndescription: "),
                "{label} must open with front matter holding `name: {dir}` and a description"
            );
        }
        problems.extend(agent_guide::check(&root, label, &text, &[]));
    }
    assert!(
        problems.is_empty(),
        "the guide names things that do not exist:\n{}",
        problems.join("\n")
    );
}

/// **1.3** `trovato plugin new` writes a guide that states the current plugin
/// API and passes the same check.
#[test]
fn a_scaffolded_plugin_gets_a_true_guide() {
    let root = project_root();
    let workspace = TempDir::new("scaffold");
    fs::write(
        workspace.0.join("Cargo.toml"),
        "[workspace]\nresolver = \"2\"\nmembers = [\n    \"plugins/existing\",\n]\n",
    )
    .unwrap();

    let name = "guide_probe";
    trovato_kernel::plugin::cli::cmd_plugin_new(&workspace.0, name).expect("scaffold the plugin");

    let label = format!("plugins/{name}/AGENTS.md");
    let guide = read(&workspace.0.join(&label));
    let (major, minor) = trovato_kernel::plugin::KERNEL_API_VERSION;
    let api = format!("{major}.{minor}");
    assert!(
        guide.contains(&api),
        "the scaffolded guide must state the plugin API {api}:\n{guide}"
    );
    assert!(
        guide.contains(name),
        "the scaffolded guide must name its plugin:\n{guide}"
    );

    let problems = agent_guide::check(&root, &label, &guide, &[&workspace.0]);
    assert!(
        problems.is_empty(),
        "the scaffolded guide names things that do not exist:\n{}",
        problems.join("\n")
    );
}

/// **1.4** The docs path script, run in a crate that depends on the SDK by
/// path, prints this checkout's `docs/`; in one that does not, it fails and
/// says why.
#[test]
fn the_docs_path_script_finds_the_pinned_docs() {
    let root = project_root();
    let script = project_root().join(".agents/skills/writing-trovato-plugins/scripts/docs-path.sh");
    assert!(script.is_file(), "{} must exist", script.display());
    let cargo = std::env::var("CARGO").unwrap_or_else(|_| "cargo".to_string());

    let probe = TempDir::new("docs-path");
    let sdk = root.join("crates/plugin-sdk");
    fs::write(
        probe.0.join("Cargo.toml"),
        format!(
            "[package]\nname = \"docs_path_probe\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n\
             [dependencies]\ntrovato-sdk = {{ path = {sdk:?} }}\n\n[workspace]\n"
        ),
    )
    .unwrap();
    fs::create_dir_all(probe.0.join("src")).unwrap();
    fs::write(probe.0.join("src/lib.rs"), "").unwrap();
    // The checkout's lock file, so resolving needs no new versions.
    fs::copy(root.join("Cargo.lock"), probe.0.join("Cargo.lock")).unwrap();

    let out = Command::new("sh")
        .arg(&script)
        .current_dir(&probe.0)
        .env("CARGO", &cargo)
        .output()
        .expect("run the docs path script");
    assert!(
        out.status.success(),
        "the docs path script failed in a crate depending on trovato-sdk:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let printed = String::from_utf8(out.stdout).unwrap();
    let printed = PathBuf::from(printed.trim());
    assert_eq!(
        printed.canonicalize().unwrap(),
        root.join("docs").canonicalize().unwrap(),
        "the script must print the docs/ directory of the checkout the SDK comes from"
    );

    let lone = TempDir::new("docs-path-none");
    fs::write(
        lone.0.join("Cargo.toml"),
        "[package]\nname = \"no_sdk_probe\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\n[workspace]\n",
    )
    .unwrap();
    fs::create_dir_all(lone.0.join("src")).unwrap();
    fs::write(lone.0.join("src/lib.rs"), "").unwrap();
    let out = Command::new("sh")
        .arg(&script)
        .current_dir(&lone.0)
        .env("CARGO", &cargo)
        .output()
        .expect("run the docs path script");
    assert!(
        !out.status.success() && out.stdout.is_empty(),
        "without trovato-sdk the script must fail and print no path"
    );
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("trovato-sdk"),
        "the failure must say trovato-sdk is not a dependency: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// **1.5** Every command and path the section "When you merge `main`" names
/// exists and would run as written, and the check catches one that would
/// not.
#[test]
fn the_merge_section_names_only_commands_that_run() {
    let root = project_root();
    let text = read(&project_root().join("AGENTS.md"));
    let problems = agent_guide::check_merge_section(&root, &text);
    assert!(
        problems.is_empty(),
        "the section `{}` names commands or paths that do not exist:\n{}",
        agent_guide::MERGE_SECTION,
        problems.join("\n")
    );

    // Each way a command can go stale is caught.
    let section = |rows: &str| {
        format!(
            "{}\n\n| File | Kind | On a conflict |\n|---|---|---|\n{rows}\n| `a` | b | c |\n| `a` | b | c |\n| `a` | b | c |\n| `a` | b | c |\n\n## Next\n",
            agent_guide::MERGE_SECTION
        )
    };
    for (row, why) in [
        (
            "| `x` | generated | `UPDATE_AGENT_GUIDE=1 cargo test -p trovato-kernel --test no_such_test` |",
            "test target",
        ),
        (
            "| `x` | generated | `NOT_READ_ANYWHERE=1 cargo test -p trovato-kernel --test agent_guide_test` |",
            "does not read",
        ),
        (
            "| `x` | generated | `cargo test -p no-such-package --test agent_guide_test` |",
            "package",
        ),
        (
            // The kernel's binary, not a package.
            "| `x` | generated | `cargo test -p trovato --test agent_guide_test` |",
            "package `trovato`",
        ),
        (
            "| `x` | generated | `cargo test -p trovato-kernel --test agent_guide_test --no-such-flag` |",
            "`cargo test` does not take",
        ),
        (
            "| `x` | generated | `cargo test -p trovato-kernel --test agent_guide_test -- --test-threds=1` |",
            "`--test-threds=1` to the test harness",
        ),
        (
            "| `x` | generated | `git checout origin/main -- x` |",
            "`git checout`",
        ),
        (
            "| `x` | generated | `git merge --no-such-flag origin/main` |",
            "`git merge` does not take",
        ),
        (
            "| `x` | append only | `./scripts/new-migration.sh --no-such-flag` |",
            "does not take",
        ),
        (
            "| `x` | append only | `./scripts/no-such-script.sh` |",
            "does not exist",
        ),
        (
            "| `x` | generated | take main's and merge by hand |",
            "names no command",
        ),
        (
            "| `crates/no/such/file.txt` | hand written | keep both |",
            "not a path",
        ),
    ] {
        let found = agent_guide::check_merge_section(&root, &section(row));
        assert!(
            found.iter().any(|p| p.contains(why)),
            "a row `{row}` must be reported ({why}); got {found:?}"
        );
    }
    assert!(
        !agent_guide::check_merge_section(&root, "# no such section\n").is_empty(),
        "a guide without the section must be reported"
    );
}
