//! The flake gate's cases, against made-up repositories and a fake test
//! binary, each in its own temporary directory: no build of the workspace,
//! no database. The case names are those of the Python tests they replace.

#![allow(clippy::unwrap_used, clippy::expect_used)] // Test code: a failed unwrap is the test failing.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::lex::{code_only, parse_items};
use super::run::{Built, Logs};
use super::*;

// ---------------------------------------------------------------------------
// The lexer
// ---------------------------------------------------------------------------

#[test]
fn test_braces_in_literals_and_comments_are_blanked() {
    let src = "let a = \"{\"; // }\n/* { /* } */ */ let b = r#\"}\"#; let c = '{'; let d: &'a str = \"\";";
    let code = code_only(src, false);
    assert_eq!(code.matches('{').count(), 0);
    assert_eq!(code.matches('}').count(), 0);
    assert_eq!(code.matches('\n').count(), 1);
    assert!(code.contains("'a str"));
}

#[test]
fn test_keep_strings_keeps_literals() {
    assert!(code_only("f(\"TROVATO_X\") // no", true).contains("\"TROVATO_X\""));
}

#[test]
fn test_items_and_test_spans() {
    let src = r#"fn helper() -> String {
    "}".to_string()
}

/// Docs.
#[tokio::test(
    flavor = "multi_thread"
)]
async fn first() {
    let s = format!("{}", 1);
}

#[test]
#[ignore]
fn second() {}

#[cfg(test)]
mod tests {
    #[test_log::test]
    fn third() {}
}
"#;
    let items = parse_items(src);
    let get = |n: &str| items.iter().find(|i| i.name == n).unwrap();
    assert!(!get("helper").is_test);
    assert_eq!((get("helper").start_line, get("helper").end_line), (1, 3));
    assert!(get("first").is_test);
    assert_eq!((get("first").start_line, get("first").end_line), (6, 11));
    assert!(get("second").is_test && get("second").ignored);
    assert!(get("tests").cfg_test);
    assert!(get("third").is_test);
}

// ---------------------------------------------------------------------------
// A made-up workspace in a git repository, committed as `main`
// ---------------------------------------------------------------------------

const WORKSPACE: &str = "[workspace]
members = [\"crates/kernel\", \"crates/kernel-test-common\"]
exclude = [\"crates/harness\"]
";

fn sh(cwd: &Path, args: &[&str]) {
    let mut cmd = Command::new(args[0]);
    // The made-up repository, even when the tests run inside a git hook.
    for v in super::select::GIT_REPO_ENV {
        cmd.env_remove(v);
    }
    let o = cmd.args(&args[1..]).current_dir(cwd).output().unwrap();
    assert!(
        o.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&o.stderr)
    );
}

struct Repo {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

impl Repo {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let r = Repo { _tmp: tmp, root };
        r.write("crates/kernel/tests/fixtures/cases.json", "[]\n");
        r.write(
            "crates/harness/Cargo.toml",
            "[workspace]\n\n[package]\nname = \"harness\"\n",
        );
        r.write(
            "crates/harness/tests/h_test.rs",
            "#[test]\nfn h() {\n    assert!(true);\n}\n",
        );
        r.write("plugins/test_probe/src/lib.rs", "pub fn tap() {}\n");
        r.write("crates/kernel/tests/fixtures/config-set/a.yml", "a: 1\n");
        std::fs::create_dir_all(r.root.join("crates/kernel/tests/common")).unwrap();
        r.write(
            "crates/kernel/tests/guide/mod.rs",
            "pub fn guide_helper() -> u32 {
    1
}

#[test]
fn g1() {
    assert_eq!(guide_helper(), 1);
}
",
        );
        r.write(
            "crates/kernel/tests/gamma_test.rs",
            r##"mod guide;

#[test]
fn loads_the_set() {
    let json = r#"
        {"a": 1}
    "#;
    load_dir("tests/fixtures/config-set", json);
}
"##,
        );
        r.write(
            "crates/kernel/src/lib.rs",
            "pub mod multi;
pub mod plan;
pub mod thing;
#[cfg(test)]
mod test_log;
",
        );
        r.write(
            "crates/kernel/src/test_log.rs",
            "pub fn capture() -> u32 {
    1
}
",
        );
        r.write(
            "crates/kernel/src/plan.rs",
            "pub fn plan() {}

#[cfg(test)]
#[path = \"plan_tests.rs\"]
mod tests;
",
        );
        r.write(
            "crates/kernel/src/plan_tests.rs",
            "#[test]
fn p1() {
    assert!(true);
}
",
        );
        r.write("Cargo.toml", WORKSPACE);
        r.write(
            "crates/kernel/Cargo.toml",
            "[package]\nname = \"trovato-kernel\"\n",
        );
        r.write(
            "crates/kernel-test-common/Cargo.toml",
            "[package]\nname = \"trovato-kernel-test-common\"\n",
        );
        r.write(
            "crates/kernel-test-common/src/lib.rs",
            "/// Docs.
pub fn shared_helper() -> u32 {
    inner_machinery()
}

fn inner_machinery() -> u32 {
    1
}

pub fn other_helper() -> u32 {
    2
}

#[cfg(test)]
mod tests {
    #[test]
    fn restores() {
        assert!(true);
    }
}
",
        );
        r.write(
            "crates/kernel/tests/alpha_test.rs",
            "mod common;

fn local_helper() -> u32 {
    1
}

#[test]
fn one() {
    assert_eq!(local_helper(), 1);
}

#[test]
fn two() {
    // a comment
    assert_eq!(2, 2);
}

#[test]
fn three() {
    let x = 1;

    assert_eq!(x, 1);

    drop(x);
}
",
        );
        r.write(
            "crates/kernel/tests/beta_test.rs",
            "#[test]
fn uses_it() {
    assert_eq!(common::shared_helper(), 1);
    let _ = include_str!(\"fixtures/cases.json\");
    load_plugin(\"test_probe\");
}
",
        );
        r.write(
            "crates/kernel/src/thing.rs",
            "pub fn production() -> u32 {
    1
}

#[cfg(test)]
fn top_fixture() -> u32 {
    7
}

#[cfg(test)]
mod tests {
    fn fixture() -> u32 {
        1
    }

    #[test]
    fn unit_one() {
        assert_eq!(super::production(), fixture());
        let _ = crate::test_log::capture();
        let _ = super::top_fixture();
    }
}
",
        );
        r.write(
            "crates/kernel/src/multi.rs",
            "#[cfg(test)]
mod a_tests {
    pub fn a_helper() -> u32 {
        1
    }
}

#[cfg(test)]
mod b_tests {
    fn b_helper() -> u32 {
        2
    }

    #[test]
    fn b_one() {
        assert_eq!(super::a_tests::a_helper() + 1, b_helper());
    }
}
",
        );
        let git = |extra: &[&str]| {
            let mut a = vec![
                "git",
                "-c",
                "user.email=t@example.com",
                "-c",
                "user.name=t",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "core.hooksPath=/dev/null",
            ];
            a.extend_from_slice(extra);
            sh(&r.root, &a);
        };
        sh(&r.root, &["git", "init", "-q", "-b", "main"]);
        git(&["add", "-A"]);
        git(&["commit", "-qm", "base"]);
        r
    }

    fn write(&self, path: &str, text: &str) {
        let p = self.root.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    fn edit(&self, path: &str, old: &str, new: &str) {
        let p = self.root.join(path);
        let s = std::fs::read_to_string(&p).unwrap();
        assert!(s.contains(old), "{path} lacks {old:?}");
        std::fs::write(p, s.replacen(old, new, 1)).unwrap();
    }

    fn select(&self) -> Vec<Pick> {
        select(&self.root, "main").map_err(|f| f.message).unwrap().0
    }

    fn picks(&self) -> BTreeSet<(String, String, String, String)> {
        self.select().iter().map(Pick::key).collect()
    }
}

fn k(kind: &str, pkg: &str, target: &str, test: &str) -> (String, String, String, String) {
    (kind.into(), pkg.into(), target.into(), test.into())
}

fn set<const N: usize>(
    items: [(String, String, String, String); N],
) -> BTreeSet<(String, String, String, String)> {
    items.into_iter().collect()
}

const KERNEL: &str = "trovato-kernel";

#[test]
fn test_nothing_changed_selects_nothing() {
    assert_eq!(Repo::new().picks(), set([]));
}

#[test]
fn test_a_changed_test_selects_that_test() {
    let r = Repo::new();
    r.edit(
        "crates/kernel/tests/alpha_test.rs",
        "assert_eq!(2, 2);",
        "assert_eq!(3, 3);",
    );
    assert_eq!(r.picks(), set([k("it", KERNEL, "alpha_test", "two")]));
}

#[test]
fn test_a_deleted_line_in_a_test_selects_that_test() {
    let r = Repo::new();
    r.edit(
        "crates/kernel/tests/alpha_test.rs",
        "    assert_eq!(2, 2);\n",
        "",
    );
    assert_eq!(r.picks(), set([k("it", KERNEL, "alpha_test", "two")]));
}

#[test]
fn an_unreadable_changed_test_fails_the_selection() {
    use std::os::unix::fs::PermissionsExt;
    let r = Repo::new();
    // Untracked, so git lists it without reading it; the gate must.
    r.write("crates/kernel/tests/zeta_test.rs", "#[test]\nfn z() {}\n");
    let p = r.root.join("crates/kernel/tests/zeta_test.rs");
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&p).is_ok() {
        // Running as root: nothing is unreadable.
        return;
    }
    let failed = select(&r.root, "main").err().and_then(|f| f.message);
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
    let message = failed.expect("an unreadable changed file selected silently");
    assert!(
        message.contains("cannot read crates/kernel/tests/zeta_test.rs"),
        "{message}"
    );
}

#[test]
fn a_git_command_ignores_a_hook_s_repository() {
    let cmd = super::select::git_command(Path::new("."));
    let removed: BTreeSet<String> = cmd
        .get_envs()
        .filter(|(_, v)| v.is_none())
        .map(|(k, _)| k.to_string_lossy().into_owned())
        .collect();
    for v in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
        assert!(removed.contains(v), "{v} is inherited");
    }
}

#[test]
fn test_a_changed_attribute_selects_the_test() {
    let r = Repo::new();
    r.edit(
        "crates/kernel/tests/alpha_test.rs",
        "#[test]\nfn one",
        "#[tokio::test]\nfn one",
    );
    assert_eq!(r.picks(), set([k("it", KERNEL, "alpha_test", "one")]));
}

#[test]
fn test_a_comment_only_change_selects_nothing() {
    let r = Repo::new();
    r.edit(
        "crates/kernel/tests/alpha_test.rs",
        "// a comment",
        "// another comment",
    );
    assert_eq!(r.picks(), set([]));
}

#[test]
fn test_a_changed_helper_selects_the_whole_file() {
    let r = Repo::new();
    r.edit(
        "crates/kernel/tests/alpha_test.rs",
        "    1\n}",
        "    1 + 0\n}",
    );
    assert_eq!(r.picks(), set([k("it", KERNEL, "alpha_test", "*")]));
}

#[test]
fn test_a_new_test_file_selects_the_whole_file() {
    let r = Repo::new();
    assert!(!r.root.join("crates/kernel/tests/epsilon_test.rs").exists());
    r.write(
        "crates/kernel/tests/epsilon_test.rs",
        "mod common;\nfn h() {}\n#[test]\nfn e() {\n    h();\n}\n",
    );
    assert_eq!(
        r.picks(),
        set([
            k("it", KERNEL, "epsilon_test", "*"),
            k("it", KERNEL, "epsilon_test", "e")
        ])
    );
}

#[test]
fn test_a_changed_shared_helper_selects_the_files_that_name_it() {
    let r = Repo::new();
    r.edit(
        "crates/kernel-test-common/src/lib.rs",
        "    1\n",
        "    1 + 0\n",
    );
    assert_eq!(r.picks(), set([k("it", KERNEL, "beta_test", "*")]));
}

#[test]
fn the_full_selection_is_what_a_change_to_every_fixture_line_selects() {
    let r = Repo::new();
    // A change to every line of the shared fixture, by the ordinary diff.
    let p = r.root.join("crates/kernel-test-common/src/lib.rs");
    let text = std::fs::read_to_string(&p).unwrap();
    let every: String = text.lines().map(|l| format!("{l} \n")).collect();
    std::fs::write(&p, every).unwrap();
    let changed = r.picks();
    std::fs::write(&p, text).unwrap();
    // The full selection on the unchanged tree.
    assert_eq!(r.picks(), set([]));
    let all: BTreeSet<_> = select_all(&r.root)
        .map_err(|f| f.message)
        .unwrap()
        .0
        .iter()
        .map(Pick::key)
        .collect();
    assert_eq!(all, changed);
    assert_eq!(
        all,
        set([
            k("it", KERNEL, "beta_test", "*"),
            k("unit", "trovato-kernel-test-common", "", "*"),
            k("unit", "trovato-kernel-test-common", "", "restores"),
        ])
    );
}

#[test]
fn the_full_selection_holds_what_any_fixture_change_selects() {
    let r = Repo::new();
    r.edit(
        "crates/kernel-test-common/src/lib.rs",
        "    1\n",
        "    1 + 0\n",
    );
    let changed = r.picks();
    assert!(!changed.is_empty());
    let all: BTreeSet<_> = select_all(&r.root)
        .map_err(|f| f.message)
        .unwrap()
        .0
        .iter()
        .map(Pick::key)
        .collect();
    assert!(
        all.is_superset(&changed),
        "{all:?} lacks some of {changed:?}"
    );
}

#[test]
fn the_full_selection_reaches_every_shared_fixture_directory() {
    let r = Repo::new();
    // Committed: a package's tests/common/ helper, the test-utils crate, and
    // a target using each.
    r.write(
        "crates/kernel/tests/common/mod.rs",
        "pub fn from_common() -> u32 {\n    1\n}\n",
    );
    r.write(
        "crates/kernel/tests/delta_test.rs",
        "mod common;\n#[test]\nfn d() {\n    assert_eq!(common::from_common(), 1);\n}\n",
    );
    r.write(
        "Cargo.toml",
        &WORKSPACE.replace(
            "\"crates/kernel-test-common\"]",
            "\"crates/kernel-test-common\", \"crates/test-utils\"]",
        ),
    );
    r.write(
        "crates/test-utils/Cargo.toml",
        "[package]\nname = \"trovato-test-utils\"\n",
    );
    r.write(
        "crates/test-utils/src/lib.rs",
        "pub fn from_utils() -> u32 {\n    2\n}\n",
    );
    r.write(
        "crates/kernel/tests/epsilon_test.rs",
        "#[test]\nfn e() {\n    assert_eq!(trovato_test_utils::from_utils(), 2);\n}\n",
    );
    sh(&r.root, &["git", "add", "-A"]);
    sh(
        &r.root,
        &[
            "git",
            "-c",
            "user.email=t@example.com",
            "-c",
            "user.name=t",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-qm",
            "more fixture",
        ],
    );
    // Untracked: a new shared helper file with a unit test of its own.
    r.write(
        "crates/kernel-test-common/src/extra.rs",
        "#[cfg(test)]\nmod tests {\n    #[test]\n    fn extra_unit() {}\n}\n",
    );
    let changed = r.picks();
    assert!(
        changed.contains(&k(
            "unit",
            "trovato-kernel-test-common",
            "extra",
            "extra_unit"
        )),
        "{changed:?}"
    );
    let all: BTreeSet<_> = select_all(&r.root)
        .map_err(|f| f.message)
        .unwrap()
        .0
        .iter()
        .map(Pick::key)
        .collect();
    assert!(
        all.is_superset(&changed),
        "{all:?} lacks some of {changed:?}"
    );
    for want in [
        k("it", KERNEL, "beta_test", "*"),
        k("it", KERNEL, "delta_test", "*"),
        k("it", KERNEL, "epsilon_test", "*"),
    ] {
        assert!(all.contains(&want), "{want:?} not in {all:?}");
    }
}

#[test]
fn the_default_selection_of_an_empty_diff_is_empty() {
    let a = parse_args(&[]);
    assert!(matches!(&a, Parsed::Run(args) if !args.all), "{a:?}");
    let r = Repo::new();
    assert!(r.select().is_empty());
}

#[test]
fn test_a_helper_nobody_names_selects_nothing() {
    let r = Repo::new();
    r.edit("crates/kernel-test-common/src/lib.rs", "    2\n", "    3\n");
    assert_eq!(r.picks(), set([]));
}

#[test]
fn test_a_helper_in_a_tests_subdirectory_is_shared() {
    let r = Repo::new();
    r.write(
        "crates/kernel/tests/common/mod.rs",
        "pub fn local_helper() {}\n",
    );
    assert_eq!(r.picks(), set([k("it", KERNEL, "alpha_test", "*")]));
}

#[test]
fn test_production_code_selects_nothing() {
    let r = Repo::new();
    r.edit(
        "crates/kernel/src/thing.rs",
        "pub fn production() -> u32 {\n    1",
        "pub fn production() -> u32 {\n    2",
    );
    assert_eq!(r.picks(), set([]));
}

#[test]
fn test_a_changed_unit_test_and_a_changed_unit_fixture() {
    let r = Repo::new();
    r.edit(
        "crates/kernel/src/thing.rs",
        "assert_eq!(super::production(), fixture());",
        "assert_eq!(fixture(), super::production());",
    );
    assert_eq!(r.picks(), set([k("unit", KERNEL, "thing", "unit_one")]));
    r.edit(
        "crates/kernel/src/thing.rs",
        "        1\n    }",
        "        1 + 0\n    }",
    );
    assert!(r.picks().contains(&k("unit", KERNEL, "thing", "*")));
}

#[test]
fn test_a_changed_fixture_file_selects_the_files_that_name_it() {
    let r = Repo::new();
    r.write("crates/kernel/tests/fixtures/cases.json", "[1]\n");
    assert_eq!(r.picks(), set([k("it", KERNEL, "beta_test", "*")]));
}

#[test]
fn test_a_changed_test_plugin_selects_the_files_that_name_it() {
    let r = Repo::new();
    r.write(
        "plugins/test_probe/src/lib.rs",
        "pub fn tap() { let _ = 1; }\n",
    );
    assert_eq!(r.picks(), set([k("it", KERNEL, "beta_test", "*")]));
}

#[test]
fn test_a_test_in_an_excluded_workspace_is_selected() {
    let r = Repo::new();
    r.edit(
        "crates/harness/tests/h_test.rs",
        "assert!(true);",
        "assert!(!false);",
    );
    assert_eq!(r.picks(), set([k("it", "harness", "h_test", "h")]));
}

#[test]
fn test_a_helper_only_reached_through_another_selects_its_users() {
    let r = Repo::new();
    r.edit(
        "crates/kernel-test-common/src/lib.rs",
        "fn inner_machinery() -> u32 {\n    1",
        "fn inner_machinery() -> u32 {\n    1 + 0",
    );
    assert_eq!(r.picks(), set([k("it", KERNEL, "beta_test", "*")]));
}

#[test]
fn test_a_test_in_a_module_a_target_includes_is_that_targets() {
    let r = Repo::new();
    r.edit(
        "crates/kernel/tests/guide/mod.rs",
        "assert_eq!(guide_helper(), 1);",
        "assert_eq!(guide_helper(), 1 + 0);",
    );
    assert_eq!(r.picks(), set([k("it", KERNEL, "gamma_test", "g1")]));
    r.edit(
        "crates/kernel/tests/guide/mod.rs",
        "    1\n}",
        "    2 - 1\n}",
    );
    assert!(r.picks().contains(&k("it", KERNEL, "gamma_test", "*")));
}

#[test]
fn test_a_line_of_a_multi_line_string_in_a_test_is_a_change() {
    let r = Repo::new();
    r.edit(
        "crates/kernel/tests/gamma_test.rs",
        "{\"a\": 1}",
        "{\"a\": 2}",
    );
    assert_eq!(
        r.picks(),
        set([k("it", KERNEL, "gamma_test", "loads_the_set")])
    );
}

#[test]
fn test_a_file_in_a_fixture_directory_selects_the_files_that_name_the_directory() {
    let r = Repo::new();
    r.write("crates/kernel/tests/fixtures/config-set/a.yml", "a: 2\n");
    assert_eq!(r.picks(), set([k("it", KERNEL, "gamma_test", "*")]));
}

#[test]
fn test_a_cfg_test_helper_module_selects_the_unit_tests_that_use_it() {
    let r = Repo::new();
    r.edit("crates/kernel/src/test_log.rs", "    1\n", "    1 + 0\n");
    let picks = r.picks();
    assert!(picks.contains(&k("unit", KERNEL, "thing", "*")));
    assert!(!picks.iter().any(|p| p.2 == "plan::tests"));
}

#[test]
fn test_a_path_declared_test_module_has_its_declared_module_path() {
    let r = Repo::new();
    r.edit(
        "crates/kernel/src/plan_tests.rs",
        "assert!(true);",
        "assert!(!false);",
    );
    assert_eq!(r.picks(), set([k("unit", KERNEL, "plan::tests", "p1")]));
}

#[test]
fn test_a_statement_commented_out_selects_its_test() {
    let r = Repo::new();
    r.edit(
        "crates/kernel/tests/alpha_test.rs",
        "    assert_eq!(2, 2);",
        "    // assert_eq!(2, 2);",
    );
    assert_eq!(r.picks(), set([k("it", KERNEL, "alpha_test", "two")]));
}

#[test]
fn test_a_statement_deleted_between_blank_lines_selects_its_test() {
    let r = Repo::new();
    r.edit(
        "crates/kernel/tests/alpha_test.rs",
        "\n    assert_eq!(x, 1);\n",
        "\n",
    );
    assert_eq!(r.picks(), set([k("it", KERNEL, "alpha_test", "three")]));
}

#[test]
fn test_a_deleted_fixture_selects_the_files_that_name_its_directory() {
    let r = Repo::new();
    std::fs::remove_file(r.root.join("crates/kernel/tests/fixtures/config-set/a.yml")).unwrap();
    assert_eq!(r.picks(), set([k("it", KERNEL, "gamma_test", "*")]));
}

#[test]
fn test_a_unit_test_in_a_shared_helper_crate_is_selected() {
    let r = Repo::new();
    r.edit(
        "crates/kernel-test-common/src/lib.rs",
        "assert!(true);",
        "assert!(!false);",
    );
    assert_eq!(
        r.picks(),
        set([k("unit", "trovato-kernel-test-common", "", "restores")])
    );
}

#[test]
fn test_a_cfg_test_helper_outside_the_test_module_selects_the_tests_using_it() {
    let r = Repo::new();
    r.edit("crates/kernel/src/thing.rs", "    7\n", "    8 - 1\n");
    assert_eq!(r.picks(), set([k("unit", KERNEL, "thing", "*")]));
}

#[test]
fn test_two_test_modules_of_one_file_are_two_groups() {
    let r = Repo::new();
    r.edit(
        "crates/kernel/src/multi.rs",
        "        1\n",
        "        2 - 1\n",
    );
    r.edit(
        "crates/kernel/src/multi.rs",
        "        2\n",
        "        1 + 1\n",
    );
    let got: BTreeSet<(String, String, Vec<String>)> = r
        .select()
        .into_iter()
        .map(|p| (p.test, p.prefix, p.names))
        .collect();
    let want: BTreeSet<(String, String, Vec<String>)> = [
        ("*".to_string(), "multi::a_tests".to_string(), vec![]),
        (
            "*".to_string(),
            "multi::b_tests".to_string(),
            vec!["b_one".to_string()],
        ),
    ]
    .into_iter()
    .collect();
    assert_eq!(got, want);
}

#[test]
fn test_uncommitted_and_untracked_changes_count() {
    let r = Repo::new();
    r.write("crates/kernel/tests/delta_test.rs", "#[test]\nfn d() {}\n");
    assert_eq!(r.picks(), set([k("it", KERNEL, "delta_test", "d")]));
}

// ---------------------------------------------------------------------------
// The run, with a fake test binary
// ---------------------------------------------------------------------------

/// A libtest stand in: runs the names after --exact, fails `flaky` when the
/// shuffle seed is FAIL_SEED, reports one test fewer when SHORT is set. Its
/// settings are in `<exe>.env` (`KEY=value` lines), its list in
/// `<exe>.tests` when that exists.
const FAKE_BINARY: &str = r#"
use std::io::Write;
fn main() {
    let args: Vec<String> = std::env::args().collect();
    let me = args[0].clone();
    let conf = std::fs::read_to_string(format!("{me}.env")).unwrap_or_default();
    let get = |k: &str| conf.lines().find_map(|l| l.strip_prefix(&format!("{k}=")).map(str::to_string));
    let rest = &args[1..];
    if rest.first().map(String::as_str) == Some("--list") {
        if rest.iter().any(|a| a == "--ignored") {
            println!("ignored_one: test");
        } else if let Ok(t) = std::fs::read_to_string(format!("{me}.tests")) {
            print!("{t}");
        } else {
            for n in get("FAKE_TESTS").unwrap_or_default().split(',') {
                println!("{n}: test");
            }
        }
        return;
    }
    let names: Vec<String> = rest.iter().skip(1).take_while(|a| !a.starts_with('-')).cloned().collect();
    let seed = rest.iter().find_map(|a| a.strip_prefix("--shuffle-seed=")).unwrap_or("").to_string();
    let mut f = std::fs::OpenOptions::new().create(true).append(true).open(get("FAKE_LOG").unwrap()).unwrap();
    // One write, so the two lanes' lines never interleave.
    let lines: String = names.iter().map(|n| format!("{n} {seed}\n")).collect();
    f.write_all(lines.as_bytes()).unwrap();
    let fail_seed = get("FAIL_SEED");
    let failed: Vec<&String> = names.iter().filter(|n| n.as_str() == "flaky" && fail_seed.as_deref() == Some(seed.as_str())).collect();
    let ran = names.len() - usize::from(get("SHORT").is_some());
    println!("running {ran} tests");
    for n in &names[..ran] {
        println!("test {n} ... {}", if failed.contains(&n) { "FAILED" } else { "ok" });
    }
    println!("test result: {}. {} passed; {} failed; 0 ignored; 0 measured; 0 filtered out",
        if failed.is_empty() { "ok" } else { "FAILED" }, ran - failed.len(), failed.len());
    std::process::exit(if failed.is_empty() { 0 } else { 101 });
}
"#;

/// Compiles the fake binary into `dir` as `name`.
fn build_fake(dir: &Path, name: &str) -> PathBuf {
    let src = dir.join(format!("{name}-src.rs"));
    std::fs::write(&src, FAKE_BINARY).unwrap();
    let exe = dir.join(name);
    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let o = Command::new(rustc)
        .args(["--edition", "2021", "-o"])
        .arg(&exe)
        .arg(&src)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(
        o.status.success(),
        "the fake binary: {}",
        String::from_utf8_lossy(&o.stderr)
    );
    exe
}

/// A directory with a fake binary, its settings and its log.
struct Fake {
    tmp: tempfile::TempDir,
    exe: PathBuf,
    log: PathBuf,
    env: Vec<(String, String)>,
}

impl Fake {
    fn new() -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let exe = build_fake(tmp.path(), "fake");
        let log = tmp.path().join("log");
        let mut f = Fake {
            tmp,
            exe,
            log,
            env: Vec::new(),
        };
        let log_path = f.log.to_string_lossy().into_owned();
        f.set("FAKE_LOG", &log_path);
        f.set("FAKE_TESTS", "flaky,steady,ignored_one");
        f
    }

    fn set(&mut self, key: &str, value: &str) {
        self.env.retain(|(k, _)| k != key);
        self.env.push((key.into(), value.into()));
        self.save();
    }

    fn unset(&mut self, key: &str) {
        self.env.retain(|(k, _)| k != key);
        self.save();
    }

    fn save(&self) {
        let text: String = self.env.iter().map(|(k, v)| format!("{k}={v}\n")).collect();
        std::fs::write(format!("{}.env", self.exe.display()), text).unwrap();
    }

    fn logs(&self) -> Logs {
        Logs {
            dir: Some(self.tmp.path().join("logs")),
            temp_root: Some(self.tmp.path().to_path_buf()),
        }
    }

    fn binary(&self) -> Binary {
        Binary {
            exe: self.exe.to_string_lossy().into_owned(),
            cwd: self.tmp.path().to_string_lossy().into_owned(),
            prefix: String::new(),
        }
    }

    fn unit(&self, selected: &[&str], neighbours: &[&str]) -> Unit {
        Unit::new(
            "pkg target",
            self.binary(),
            selected.iter().map(|s| s.to_string()).collect(),
            neighbours.iter().map(|s| s.to_string()).collect(),
        )
    }

    fn gate_with(
        &self,
        mut units: Vec<Unit>,
        seed: u64,
        rerun: &str,
        logs: &Logs,
    ) -> (i32, String) {
        let mut out = Vec::new();
        let rc = run_gate(
            &mut units,
            seed,
            4,
            rerun,
            logs,
            &Planner::Rules(Costs::default(), None),
            &mut out,
        )
        .map_err(|f| f.message)
        .unwrap();
        (rc, String::from_utf8(out).unwrap())
    }

    fn gate(&self, units: Vec<Unit>) -> (i32, String) {
        self.gate_with(units, 1000, "./scripts/flake-gate.sh", &self.logs())
    }

    fn lines(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn counts(&self) -> std::collections::BTreeMap<String, usize> {
        let mut c = std::collections::BTreeMap::new();
        for l in self.lines() {
            *c.entry(l.split(' ').next().unwrap().to_string())
                .or_insert(0) += 1;
        }
        c
    }
}

#[test]
fn test_every_selected_test_runs_twenty_times_in_each_lane() {
    let f = Fake::new();
    let (rc, out) = f.gate(vec![f.unit(&["flaky"], &["steady"])]);
    assert_eq!(rc, 0, "{out}");
    let want: std::collections::BTreeMap<String, usize> = [
        ("flaky".to_string(), 2 * RUNS),
        ("steady".to_string(), 2 * RUNS),
    ]
    .into_iter()
    .collect();
    assert_eq!(f.counts(), want);
    let seeds: BTreeSet<String> = f
        .lines()
        .iter()
        .map(|l| l.split(' ').nth(1).unwrap().to_string())
        .collect();
    assert_eq!(
        seeds.len(),
        2 * RUNS,
        "a seed of its own for each lane and run"
    );
}

#[test]
fn test_one_failure_fails_the_gate_and_names_run_lane_and_seed() {
    let mut f = Fake::new();
    f.set("FAIL_SEED", &(1000 + 2 * 6 + 1).to_string()); // run 7, lane B
    let (rc, out) = f.gate(vec![f.unit(&["flaky"], &["steady"])]);
    assert_eq!(rc, 1);
    assert!(
        out.contains("flaky failed (selected) in run 7 of 20, lane B, seed 1013 (base seed 1000)"),
        "{out}"
    );
    assert!(out.contains("FLAKE_GATE_SEED=1000"));
    assert_eq!(
        f.counts()["flaky"],
        2 * 7,
        "stops after the run that failed"
    );
}

#[test]
fn test_a_process_that_ran_fewer_tests_than_asked_fails() {
    let mut f = Fake::new();
    f.set("SHORT", "1");
    let (rc, out) = f.gate(vec![f.unit(&["flaky", "steady"], &[])]);
    assert_eq!(rc, 1);
    assert!(out.contains("1 of 2 tests reported"), "{out}");
}

#[test]
fn test_a_large_selection_samples_and_never_runs_a_test_zero_times() {
    let f = Fake::new();
    let names: Vec<String> = (0..SAMPLE_CAP + 5).map(|i| format!("t{i:02}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let (rc, out) = f.gate(vec![f.unit(&refs, &[])]);
    assert_eq!(rc, 0, "{out}");
    let c = f.counts();
    assert_eq!(
        c.keys().cloned().collect::<BTreeSet<_>>(),
        names.iter().cloned().collect()
    );
    let full = names.iter().filter(|n| c[*n] == 2 * RUNS).count();
    let reduced = names.iter().filter(|n| c[*n] == 2 * REDUCED_RUNS).count();
    assert_eq!((full, reduced), (SAMPLE_CAP, 5));
    assert!(out.contains("the sample:"));
}

#[test]
fn test_a_failure_prints_the_whole_command_and_the_whole_gate_rerun() {
    let mut f = Fake::new();
    let mut names = vec!["flaky".to_string()];
    names.extend((0..SAMPLE_CAP + 5).map(|i| format!("t{i:02}")));
    f.set("FAIL_SEED", "1000");
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let (rc, text) = f.gate_with(
        vec![f.unit(&refs, &[])],
        1000,
        "./scripts/flake-gate.sh --base origin/x --prebuilt m.txt",
        &f.logs(),
    );
    assert_eq!(rc, 1, "{text}");
    let cmd = text.lines().find(|l| l.starts_with("  (cd ")).unwrap();
    for n in &names {
        assert!(cmd.contains(&format!(" {n} ")), "{n} in {cmd}");
    }
    assert!(cmd.contains("--test-threads=4"));
    assert!(cmd.contains("--shuffle-seed=1000"));
    assert!(
        text.contains(
            "FLAKE_GATE_SEED=1000 ./scripts/flake-gate.sh --base origin/x --prebuilt m.txt"
        )
    );
}

#[test]
fn test_the_log_directory_is_its_own_and_removed_on_a_pass() {
    let mut f = Fake::new();
    let d = tempfile::tempdir().unwrap();
    let logs = Logs {
        dir: None,
        temp_root: Some(d.path().to_path_buf()),
    };
    let listing = || -> Vec<String> {
        std::fs::read_dir(d.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    };
    let (rc, out) = f.gate_with(
        vec![f.unit(&["steady"], &[])],
        1000,
        "./scripts/flake-gate.sh",
        &logs,
    );
    assert_eq!(rc, 0, "{out}");
    assert_eq!(listing(), Vec::<String>::new());
    f.set("FAIL_SEED", "1000");
    let (rc, out) = f.gate_with(
        vec![f.unit(&["flaky"], &[])],
        1000,
        "./scripts/flake-gate.sh",
        &logs,
    );
    assert_eq!(rc, 1, "{out}");
    let kept = listing();
    assert_eq!(kept.len(), 1);
    assert!(
        out.contains(&d.path().join(&kept[0]).display().to_string()),
        "{out}"
    );
    f.unset("FAIL_SEED");
}

#[test]
fn test_the_counts_are_constants() {
    assert_eq!((RUNS, REDUCED_RUNS), (20, 5));
    const { assert!(REDUCED_RUNS > 0) };
}

#[test]
fn test_a_listed_ignored_test_is_known_as_ignored() {
    let f = Fake::new();
    let listed = list_tests(&f.binary()).map_err(|f| f.message).unwrap();
    assert!(listed.contains(&("ignored_one".to_string(), true)));
    assert!(listed.contains(&("flaky".to_string(), false)));
}

// ---------------------------------------------------------------------------
// A change carried through `select` and `plan_units` into fake test
// binaries: which tests run, and beside what
// ---------------------------------------------------------------------------

struct Plan {
    repo: Repo,
    bins: tempfile::TempDir,
}

impl Plan {
    fn new() -> Self {
        Plan {
            repo: Repo::new(),
            bins: tempfile::tempdir().unwrap(),
        }
    }

    fn log(&self) -> PathBuf {
        self.bins.path().join("log")
    }

    fn logs(&self) -> Logs {
        Logs {
            dir: Some(self.bins.path().join("logs")),
            temp_root: Some(self.bins.path().to_path_buf()),
        }
    }

    fn fake(&self, name: &str, tests: &[&str]) -> String {
        let exe = build_fake(self.bins.path(), name);
        std::fs::write(
            format!("{}.env", exe.display()),
            format!("FAKE_LOG={}\nFAKE_TESTS=\n", self.log().display()),
        )
        .unwrap();
        let list: String = tests.iter().map(|t| format!("{t}: test\n")).collect();
        std::fs::write(format!("{}.tests", exe.display()), list).unwrap();
        exe.to_string_lossy().into_owned()
    }

    fn plan(&self, prebuilt: Option<&str>, built: &Built) -> (Vec<Unit>, String) {
        let picks = self.repo.select();
        let mut out = Vec::new();
        let mut build = |_: &Path,
                         _: &BTreeSet<(String, String)>,
                         _: &BTreeSet<String>,
                         _: &mut dyn std::io::Write| { Ok(built.clone()) };
        let units = plan_units(&self.repo.root, &picks, prebuilt, &mut build, &mut out)
            .map_err(|f| f.message)
            .unwrap();
        (units, String::from_utf8(out).unwrap())
    }

    fn run(&self, units: &mut [Unit]) -> i32 {
        let mut out = Vec::new();
        run_gate(
            units,
            7,
            4,
            "./scripts/flake-gate.sh",
            &self.logs(),
            &Planner::Rules(Costs::default(), None),
            &mut out,
        )
        .map_err(|f| f.message)
        .unwrap()
    }

    fn counts(&self) -> std::collections::BTreeMap<String, usize> {
        let mut c = std::collections::BTreeMap::new();
        for l in std::fs::read_to_string(self.log()).unwrap().lines() {
            *c.entry(l.split(' ').next().unwrap().to_string())
                .or_insert(0) += 1;
        }
        c
    }
}

fn shape(units: &[Unit]) -> Vec<(Vec<String>, Vec<String>)> {
    units
        .iter()
        .map(|u| (u.selected.clone(), u.neighbours.clone()))
        .collect()
}

fn strings(v: &[&str]) -> Vec<String> {
    v.iter().map(|s| s.to_string()).collect()
}

#[test]
fn test_two_changed_groups_of_one_file_both_run() {
    let p = Plan::new();
    let exe = p.fake(
        "unit",
        &[
            "multi::b_tests::b_one",
            "thing::tests::unit_one",
            "plan::tests::p1",
        ],
    );
    let built: Built = [(
        (KERNEL.to_string(), "unit".to_string(), String::new()),
        vec![exe],
    )]
    .into_iter()
    .collect();
    p.repo.edit(
        "crates/kernel/src/multi.rs",
        "        1\n",
        "        2 - 1\n",
    );
    p.repo.edit(
        "crates/kernel/src/multi.rs",
        "        2\n",
        "        1 + 1\n",
    );
    let (mut units, out) = p.plan(None, &built);
    assert_eq!(
        shape(&units),
        vec![(strings(&["multi::b_tests::b_one"]), vec![])],
        "{out}"
    );
    assert_eq!(p.run(&mut units), 0);
    let want: std::collections::BTreeMap<String, usize> =
        [("multi::b_tests::b_one".to_string(), 2 * RUNS)]
            .into_iter()
            .collect();
    assert_eq!(p.counts(), want);
}

#[test]
fn test_a_target_weighed_in_three_columns_is_known_heavy() {
    let p = Plan::new();
    let exe = p.fake("alpha", &["one", "two", "three"]);
    let manifest = p.bins.path().join("manifest.txt");
    std::fs::write(
        &manifest,
        format!(
            "test trovato-kernel alpha_test {exe} {}\n",
            p.bins.path().display()
        ),
    )
    .unwrap();
    let manifest = manifest.to_string_lossy().into_owned();
    let weights = p.repo.root.join(".config/ci-test-weights.txt");
    std::fs::create_dir_all(weights.parent().unwrap()).unwrap();
    p.repo.edit(
        "crates/kernel/tests/alpha_test.rs",
        "assert_eq!(2, 2);",
        "assert_eq!(3, 3);",
    );
    std::fs::write(&weights, "trovato-kernel::alpha_test 219.4 0.0\n").unwrap();
    let (units, out) = p.plan(Some(&manifest), &Built::new());
    assert_eq!(shape(&units), vec![(strings(&["two"]), vec![])], "{out}");
    assert!(out.contains("weight 219.4 s"), "{out}");
    std::fs::write(&weights, "trovato-kernel::alpha_test 5.0 0.1\n").unwrap();
    let (mut units, out) = p.plan(Some(&manifest), &Built::new());
    assert_eq!(
        shape(&units),
        vec![(strings(&["two"]), strings(&["one", "three"]))],
        "{out}"
    );
    assert_eq!(p.run(&mut units), 0);
    let want: std::collections::BTreeMap<String, usize> =
        [("one", 2 * RUNS), ("two", 2 * RUNS), ("three", 2 * RUNS)]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
    assert_eq!(p.counts(), want);
}

#[test]
fn test_load_weights_reads_the_seconds_of_every_line() {
    let p = Plan::new();
    std::fs::create_dir_all(p.repo.root.join(".config")).unwrap();
    std::fs::write(
        p.repo.root.join(".config/ci-test-weights.txt"),
        "# a comment\ntrovato-kernel::a 4.4\ntrovato-kernel::b 219.4 0.0\ntrovato-kernel::c 160.3 0.6\n",
    )
    .unwrap();
    let want: std::collections::BTreeMap<String, f64> = [
        ("trovato-kernel::a", 4.4),
        ("trovato-kernel::b", 219.4),
        ("trovato-kernel::c", 160.3),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_string(), v))
    .collect();
    assert_eq!(load_weights(&p.repo.root), want);
}

// ---------------------------------------------------------------------------
// What the port adds: Python's formatting and argument handling
// ---------------------------------------------------------------------------

#[test]
fn weights_print_as_python_g_does() {
    use super::run::fmt_g;
    assert_eq!(fmt_g(219.4), "219.4");
    assert_eq!(fmt_g(20.0), "20");
    assert_eq!(fmt_g(5.0), "5");
    assert_eq!(fmt_g(0.1), "0.1");
    assert_eq!(fmt_g(1234567.0), "1.23457e+06");
    assert_eq!(fmt_g(0.00001), "1e-05");
}

#[test]
fn the_arguments_parse_as_argparse_did() {
    let a = |v: &[&str]| parse_args(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
    assert_eq!(
        a(&[]),
        Parsed::Run(Args {
            base: "origin/main".into(),
            ..Args::default()
        })
    );
    assert_eq!(
        a(&["--base", "origin/x", "--prebuilt=m.txt", "--select-only"]),
        Parsed::Run(Args {
            base: "origin/x".into(),
            all: false,
            select_only: true,
            prebuilt: Some("m.txt".into()),
            manifest_from: None,
            time_budget: false,
            daily: false,
            test: None,
        })
    );
    assert_eq!(
        a(&["--sel", "--b=y"]),
        Parsed::Run(Args {
            base: "y".into(),
            all: false,
            select_only: true,
            prebuilt: None,
            manifest_from: None,
            time_budget: false,
            daily: false,
            test: None,
        })
    );
    assert_eq!(
        a(&["--all", "--select-only"]),
        Parsed::Run(Args {
            base: "origin/main".into(),
            all: true,
            select_only: true,
            prebuilt: None,
            manifest_from: None,
            time_budget: false,
            daily: false,
            test: None,
        })
    );
    assert!(
        matches!(a(&["--all=x"]), Parsed::Error(m) if m.contains("argument --all: ignored explicit argument 'x'"))
    );
    assert_eq!(
        a(&["--manifest-from", "cargo.json"]),
        Parsed::Run(Args {
            base: "origin/main".into(),
            manifest_from: Some("cargo.json".into()),
            ..Args::default()
        })
    );
    assert!(matches!(a(&["--base"]), Parsed::Error(_)));
    assert!(matches!(a(&["--nope"]), Parsed::Error(_)));
    assert!(matches!(a(&["stray"]), Parsed::Error(_)));
    assert_eq!(a(&["-h"]), Parsed::Help);
    assert!(
        matches!(a(&["--help=x"]), Parsed::Error(m) if m.contains("ignored explicit argument 'x'"))
    );
    assert!(
        matches!(a(&["--select-only=x"]), Parsed::Error(m) if m.contains("ignored explicit argument 'x'"))
    );
    // An empty manifest path is no manifest: Python tested it for truth.
    assert_eq!(
        a(&["--prebuilt="]),
        Parsed::Run(Args {
            base: "origin/main".into(),
            ..Args::default()
        })
    );
}

#[test]
fn the_largest_seed_whose_lanes_fit_is_accepted() {
    // The last lane's seed is the base plus 2 * RUNS - 1.
    let top = u64::MAX - (2 * RUNS as u64 - 1);
    assert_eq!(parse_seed(&top.to_string()), Some(top));
    assert_eq!(parse_seed(&(top + 1).to_string()), None);
    assert_eq!(parse_seed("17"), Some(17));
    assert_eq!(parse_seed("+17"), None);
    assert_eq!(parse_seed("x"), None);
}

// ---------------------------------------------------------------------------
// Binaries other jobs built: the manifest's unit and harness lines
// ---------------------------------------------------------------------------

#[test]
fn flake_manifest_loads_module_test_and_unit_lines() {
    let p = Plan::new();
    let m = p.bins.path().join("manifest.txt");
    std::fs::write(
        &m,
        "bundle /t/bundle1\n\
         module alpha_test /t/bundle1\n\
         test trovato-kernel cluster_test /t/cluster_test-1 /r/crates/kernel\n\
         test harness h_test /h/h_test-2 /r/crates/harness\n\
         unit trovato-kernel /t/trovato_kernel-3\n\
         unit trovato-kernel /t/trovato-4\n\
         unit trovato-kernel /t/trovato-4\n\
         unit harness /h/harness-5\n\
         bin /t/trovato\n",
    )
    .unwrap();
    let got = load_manifest(Path::new("/r"), &m.to_string_lossy()).unwrap();
    assert_eq!(
        got.modules["alpha_test"],
        Binary {
            exe: "/t/bundle1".into(),
            cwd: "/r/crates/kernel".into(),
            prefix: "alpha_test::".into()
        }
    );
    assert_eq!(
        got.tests[&(KERNEL.to_string(), "cluster_test".to_string())],
        Binary {
            exe: "/t/cluster_test-1".into(),
            cwd: "/r/crates/kernel".into(),
            prefix: String::new()
        }
    );
    assert_eq!(
        got.tests[&("harness".to_string(), "h_test".to_string())].exe,
        "/h/h_test-2"
    );
    let units: Vec<(String, Vec<String>)> = got.units.into_iter().collect();
    assert_eq!(
        units,
        vec![
            ("harness".to_string(), strings(&["/h/harness-5"])),
            (
                KERNEL.to_string(),
                strings(&["/t/trovato_kernel-3", "/t/trovato-4"]),
            ),
        ],
        "a line each, a repeated line once"
    );
}

/// Cargo's message for a test executable `exe` of `pkg`'s target `name`.
fn artifact(pkg: &str, name: &str, kind: &str, exe: &str, test: bool) -> String {
    serde_json::json!({
        "reason": "compiler-artifact",
        "package_id": format!("path+file:///r/x#{pkg}@0.1.0"),
        "target": {"name": name, "kind": [kind]},
        "profile": {"test": test},
        "executable": exe,
    })
    .to_string()
}

#[test]
fn flake_manifest_lines_come_from_cargo_s_messages() {
    let p = Plan::new();
    let json = [
        artifact(KERNEL, "trovato_kernel", "lib", "/t/trovato_kernel-1", true),
        artifact(KERNEL, "trovato", "bin", "/t/trovato-2", true),
        // The binary itself, not its tests: not a test executable.
        artifact(KERNEL, "trovato", "bin", "/t/trovato", false),
        artifact(KERNEL, "cluster_test", "test", "/t/cluster_test-3", true),
        artifact("harness", "harness", "lib", "/h/harness-4", true),
        artifact("harness", "h_test", "test", "/h/h_test-5", true),
        r#"{"reason":"build-finished","success":true}"#.to_string(),
        "not json".to_string(),
    ]
    .join("\n");
    let built = cargo_artifacts(&json).unwrap();
    let root = &p.repo.root;
    let lines = manifest_lines(root, &built).unwrap();
    let r = root.display();
    assert_eq!(
        lines,
        vec![
            format!("test harness h_test /h/h_test-5 {r}/crates/harness"),
            "unit harness /h/harness-4".to_string(),
            format!("test {KERNEL} cluster_test /t/cluster_test-3 {r}/crates/kernel"),
            format!("unit {KERNEL} /t/trovato_kernel-1"),
            format!("unit {KERNEL} /t/trovato-2"),
        ]
    );
    // What it writes, the gate reads back as it would have built it.
    let m = p.bins.path().join("lines.txt");
    std::fs::write(&m, lines.join("\n") + "\n").unwrap();
    let got = load_manifest(root, &m.to_string_lossy()).unwrap();
    assert_eq!(
        got.units[KERNEL],
        strings(&["/t/trovato_kernel-1", "/t/trovato-2"])
    );
    assert_eq!(
        got.tests[&("harness".to_string(), "h_test".to_string())].cwd,
        format!("{r}/crates/harness")
    );
}

#[test]
fn flake_unit_tests_run_from_the_manifest_and_only_the_missing_are_built() {
    let p = Plan::new();
    let exe = p.fake("unit", &["thing::tests::unit_one", "plan::tests::p1"]);
    p.repo.edit(
        "crates/kernel/src/thing.rs",
        "fn unit_one() {",
        "fn unit_one() {\n        let _ = 0;",
    );
    p.repo.edit(
        "crates/harness/tests/h_test.rs",
        "assert!(true);",
        "assert!(!false);",
    );
    let h = p.fake("h_test", &["h"]);
    let m = p.bins.path().join("manifest.txt");
    std::fs::write(&m, format!("unit {KERNEL} {exe}\n")).unwrap();
    let picks = p.repo.select();
    let mut asked: Vec<(BTreeSet<(String, String)>, BTreeSet<String>)> = Vec::new();
    let mut build = |_: &Path,
                     its: &BTreeSet<(String, String)>,
                     units: &BTreeSet<String>,
                     _: &mut dyn std::io::Write| {
        asked.push((its.clone(), units.clone()));
        Ok([(
            (
                "harness".to_string(),
                "test".to_string(),
                "h_test".to_string(),
            ),
            vec![h.clone()],
        )]
        .into_iter()
        .collect())
    };
    let mut out = Vec::new();
    let units = plan_units(
        &p.repo.root,
        &picks,
        Some(&m.to_string_lossy()),
        &mut build,
        &mut out,
    )
    .map_err(|f| f.message)
    .unwrap();
    let out = String::from_utf8(out).unwrap();
    assert_eq!(
        asked,
        vec![(
            [("harness".to_string(), "h_test".to_string())]
                .into_iter()
                .collect(),
            BTreeSet::new()
        )],
        "the unit tests the manifest names are not built: {out}"
    );
    assert!(
        out.contains(
            "note: the prebuilt manifest has no binary for harness's h_test, so the gate builds it"
        ),
        "{out}"
    );
    assert!(!out.contains("no unit test binary of"), "{out}");
    let by_label: Vec<(&str, &str)> = units
        .iter()
        .map(|u| (u.label.as_str(), u.binary.exe.as_str()))
        .collect();
    assert_eq!(
        by_label,
        vec![
            ("harness h_test", h.as_str()),
            (&*format!("{KERNEL} unit tests (unit)"), exe.as_str()),
        ]
    );
    assert_eq!(units[1].selected, strings(&["thing::tests::unit_one"]));

    // With no unit line, the gate builds the package's unit tests and says so.
    std::fs::write(&m, "").unwrap();
    let mut asked_units: Vec<BTreeSet<String>> = Vec::new();
    let mut build = |_: &Path,
                     _: &BTreeSet<(String, String)>,
                     units: &BTreeSet<String>,
                     _: &mut dyn std::io::Write| {
        asked_units.push(units.clone());
        Ok(Built::new())
    };
    let mut out = Vec::new();
    let _ = plan_units(
        &p.repo.root,
        &picks,
        Some(&m.to_string_lossy()),
        &mut build,
        &mut out,
    );
    let out = String::from_utf8(out).unwrap();
    assert_eq!(
        asked_units,
        vec![[KERNEL.to_string()].into_iter().collect()]
    );
    assert!(
        out.contains(&format!(
            "note: the prebuilt manifest has no unit test binary of {KERNEL}, so the gate builds them"
        )),
        "{out}"
    );
}

fn pick(kind: &str, package: &str, target: &str) -> Pick {
    Pick {
        kind: kind.into(),
        package: package.into(),
        target: target.into(),
        test: "*".into(),
        reason: String::new(),
        ignored: false,
        path: String::new(),
        names: Vec::new(),
        prefix: String::new(),
    }
}

#[test]
fn flake_a_selection_waits_only_for_the_artifacts_it_needs() {
    let pkgs = vec![
        super::select::Package {
            name: KERNEL.into(),
            dir: "crates/kernel".into(),
            workspace: String::new(),
        },
        super::select::Package {
            name: "trovato-pagefind-harness".into(),
            dir: "crates/pagefind-harness".into(),
            workspace: "crates/pagefind-harness".into(),
        },
    ];
    let names = |picks: &[Pick]| -> Vec<&'static str> {
        prebuilt_groups(picks, &pkgs)
            .iter()
            .map(|g| g.artifact)
            .collect()
    };
    assert!(names(&[pick("it", KERNEL, "alpha_test")]).is_empty());
    assert_eq!(
        names(&[pick("unit", KERNEL, "")]),
        vec!["prebuilt-unit-tests"]
    );
    assert_eq!(
        names(&[pick("it", KERNEL, "cluster_test")]),
        vec!["prebuilt-cluster-test"]
    );
    assert_eq!(
        names(&[
            pick("it", "trovato-pagefind-harness", "tokenizer_parity"),
            pick("it", KERNEL, "cluster_test"),
            pick("unit", KERNEL, "thing"),
        ]),
        vec![
            "prebuilt-unit-tests",
            "prebuilt-cluster-test",
            "prebuilt-pagefind-harness"
        ]
    );
}

#[test]
fn flake_each_prebuilt_group_is_uploaded_by_the_job_it_names() {
    let ci = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.github/workflows/ci.yml"),
    )
    .unwrap();
    // To the next job: a line indented two spaces, a key or a comment.
    let next = regex::Regex::new(r"\n  [a-z#]").unwrap();
    for g in PREBUILT_GROUPS {
        let at = ci
            .find(&format!("\n    name: {}\n", g.job))
            .unwrap_or_else(|| panic!("ci.yml has no job named {}", g.job));
        let job_end = next
            .find(&ci[at + 1..])
            .map_or(ci.len(), |m| at + 1 + m.start());
        let job = &ci[at..job_end];
        assert!(
            job.contains(&format!("name: {}\n", g.artifact)),
            "the {} job does not upload {}",
            g.job,
            g.artifact
        );
        assert!(
            job.contains("--manifest-from"),
            "the {} job does not write its manifest from cargo's messages",
            g.job
        );
    }
}

/// A fake binary of its own for each of two units, the first failing in run
/// `run` lane A.
fn two_units(run: usize) -> (Fake, Fake, Vec<Unit>) {
    let mut first = Fake::new();
    first.set("FAIL_SEED", &(1000 + 2 * (run - 1)).to_string());
    let second = Fake::new();
    let units = vec![
        Unit::new(
            "pkg first_test",
            first.binary(),
            strings(&["flaky"]),
            vec![],
        ),
        Unit::new(
            "pkg second_test",
            second.binary(),
            strings(&["flaky", "steady"]),
            vec![],
        ),
    ];
    (first, second, units)
}

#[test]
fn flake_a_failing_unit_stops_the_gate_before_any_later_unit_starts() {
    let (first, second, units) = two_units(1);
    let (rc, out) = first.gate(units);
    assert_eq!(rc, 1, "{out}");
    assert!(
        second.lines().is_empty(),
        "the unit after the failing one never started: {:?}",
        second.lines()
    );
    assert_eq!(
        first.counts()["flaky"],
        2,
        "both lanes of the failing unit ran, once"
    );
    assert!(
        out.contains("::error::flake gate: pkg first_test: flaky failed (selected) in run 1 of 20, lane A, seed 1000 (base seed 1000)"),
        "{out}"
    );
    assert!(
        out.contains("flake gate: stopped at unit 1 of 2 (pkg first_test) in run 1; no further unit or run starts"),
        "{out}"
    );
    assert!(out.contains("  run 1/20: 2 process(es), FAILED"), "{out}");
    assert!(
        out.contains("---- output of run 1, lane A: pkg first_test ("),
        "{out}"
    );
    // Both lanes' logs are whole: each ends with its result line.
    let logs = first.logs().dir.unwrap();
    for lane in ['A', 'B'] {
        let log = std::fs::read_to_string(logs.join(format!("run1-lane{lane}-unit0.log"))).unwrap();
        assert!(log.contains("test result:"), "lane {lane}: {log}");
    }
    assert!(!logs.join("run1-laneA-unit1.log").exists());
}

#[test]
fn flake_a_failure_in_a_later_run_stops_that_run_at_its_unit() {
    let (first, second, units) = two_units(3);
    let (rc, out) = first.gate(units);
    assert_eq!(rc, 1, "{out}");
    assert_eq!(first.counts()["flaky"], 2 * 3);
    assert_eq!(
        second.counts()["flaky"],
        2 * 2,
        "the second unit ran in the two runs before, not in the run that failed"
    );
    assert!(out.contains("in run 3 of 20, lane A"), "{out}");
    assert!(!out.contains("run 4/20"), "{out}");
}

// ── The time budget (B575am) ────────────────────────────────────────────────

/// A unit for the planner alone (its binary never runs): `direct` of the
/// `selected` are the tests the change adds or changes.
fn plan_unit(
    label: &str,
    selected: &[&str],
    direct: &[&str],
    neighbours: &[&str],
    weight: Option<f64>,
    listed: usize,
) -> Unit {
    let mut u = Unit::new(
        label,
        Binary {
            exe: "/nonexistent".into(),
            cwd: "/".into(),
            prefix: String::new(),
        },
        strings(selected),
        strings(neighbours),
    );
    u.direct = direct.iter().map(|s| s.to_string()).collect();
    u.weight = weight;
    u.listed = listed;
    u
}

/// The planned test time recomputed from the units' runs alone, by the
/// stated rule: per run, a unit running `n` selected tests and its
/// neighbours costs `@per_target`, its start (`START_SECONDS`, at most its
/// weight) and the rest of its weight (or `@default`) times
/// `PARALLEL_SHARE * (n + neighbours) / listed`, at most all of it.
fn planned_seconds(units: &[Unit], costs: &Costs) -> f64 {
    let mut total = 0.0;
    for u in units {
        for run in 1..=RUNS {
            let n = u.runs.values().filter(|r| **r >= run).count();
            if n == 0 {
                continue;
            }
            let running = n + u.neighbours.len();
            let listed = u.listed.max(running).max(1);
            let w = u.weight.unwrap_or(costs.default_weight);
            let start = super::plan::START_SECONDS.min(w);
            let share = (super::plan::PARALLEL_SHARE * running as f64 / listed as f64).min(1.0);
            total += costs.per_target + start + (w - start) * share;
        }
    }
    total
}

fn plan_of(units: &mut [Unit], seed: u64, budget: Option<f64>) -> (super::plan::Plan, String) {
    let b = budget.map(|s| Budget {
        seconds: s,
        how: "a test".into(),
    });
    let mut out = Vec::new();
    let (plan, _) = plan_runs(units, seed, &Costs::default(), b.as_ref(), &mut out).unwrap();
    (plan, String::from_utf8(out).unwrap())
}

fn runs_of(units: &[Unit]) -> Vec<(String, String, usize)> {
    units
        .iter()
        .flat_map(|u| {
            u.selected.iter().map(|n| {
                (
                    u.label.clone(),
                    n.clone(),
                    u.runs.get(n).copied().unwrap_or(0),
                )
            })
        })
        .collect()
}

/// Two targets: a light one (whole every run, 5 s) with a changed test and
/// a helper-selected one, and a heavy one (100 s over 50 tests, run alone)
/// with one changed test and 59 selected through a helper.
fn budget_units() -> Vec<Unit> {
    let heavy: Vec<String> = (0..59).map(|i| format!("h{i:02}")).collect();
    let mut sel: Vec<&str> = heavy.iter().map(String::as_str).collect();
    sel.push("changed_heavy");
    vec![
        plan_unit(
            "pkg light_test",
            &["changed_light", "helper_light"],
            &["changed_light"],
            &["other"],
            Some(5.0),
            3,
        ),
        plan_unit(
            "pkg heavy_test",
            &sel,
            &["changed_heavy"],
            &[],
            Some(100.0),
            100,
        ),
    ]
}

#[test]
fn flake_budget_a_selection_within_it_runs_as_without_one() {
    for make in [
        || {
            vec![plan_unit(
                "pkg t",
                &["a", "b"],
                &["a"],
                &["c"],
                Some(4.0),
                3,
            )]
        },
        budget_units as fn() -> Vec<Unit>,
    ] {
        let mut free = make();
        let (free_plan, _) = plan_of(&mut free, 11, None);
        let mut within = make();
        let (plan, out) = plan_of(&mut within, 11, Some(free_plan.estimate + 1.0));
        assert!(!plan.budgeted, "{out}");
        assert_eq!(runs_of(&within), runs_of(&free));
        assert!(out.contains("within the budget"), "{out}");
        assert!((plan.planned - planned_seconds(&within, &Costs::default())).abs() < 1e-6);
    }
    // Without a budget, today's rules: a selection past the cap is sampled.
    let mut units = budget_units();
    let (plan, out) = plan_of(&mut units, 11, None);
    assert!(!plan.budgeted);
    assert_eq!(plan.sample.len(), SAMPLE_CAP, "{out}");
    let full = runs_of(&units).iter().filter(|r| r.2 == RUNS).count();
    let reduced = runs_of(&units)
        .iter()
        .filter(|r| r.2 == REDUCED_RUNS)
        .count();
    assert_eq!((full, reduced), (SAMPLE_CAP, 62 - SAMPLE_CAP));
    assert!(out.contains("no time budget"), "{out}");
}

#[test]
fn flake_budget_over_it_runs_the_changed_tests_first_and_never_past_it() {
    let costs = Costs::default();
    for budget in [10.0, 150.0, 200.0, 400.0, 900.0] {
        let mut units = budget_units();
        let (plan, out) = plan_of(&mut units, 5, Some(budget));
        assert!(plan.budgeted, "{budget}: {out}");
        let planned = planned_seconds(&units, &costs);
        assert!(
            planned <= budget + 1e-6,
            "{budget}: planned {planned}: {out}"
        );
        assert!((plan.planned - planned).abs() < 1e-6);
        let runs = runs_of(&units);
        let direct: Vec<usize> = runs
            .iter()
            .filter(|r| r.1.starts_with("changed_"))
            .map(|r| r.2)
            .collect();
        assert_eq!(direct.len(), 2);
        assert!(
            direct.iter().all(|r| *r == plan.direct_runs && *r >= 1),
            "{direct:?}"
        );
        // The changed tests get every run that fits before any other test
        // gets one: one run more of them alone would not fit. (Another test
        // may still run when it costs nothing more: one of a target that
        // already runs whole.)
        if plan.direct_runs < RUNS {
            let mut more = budget_units();
            for u in &mut more {
                let d = u.direct.clone();
                for n in d {
                    u.runs.insert(n, plan.direct_runs + 1);
                }
            }
            assert!(planned_seconds(&more, &costs) > budget, "{budget}: {out}");
        }
        // The rest: the sample at RUNS, then REDUCED_RUNS, else not run; a
        // test left out would not have fitted at REDUCED_RUNS.
        for r in runs.iter().filter(|r| !r.1.starts_with("changed_")) {
            assert!([0, REDUCED_RUNS, RUNS].contains(&r.2), "{r:?}");
        }
        assert!(plan.sample.len() <= SAMPLE_CAP);
        for (lab, name) in &plan.left {
            let mut probe = units.clone();
            let u = probe.iter_mut().find(|u| &u.label == lab).unwrap();
            u.runs.insert(name.clone(), REDUCED_RUNS);
            assert!(
                planned_seconds(&probe, &costs) > budget + 1e-6,
                "{budget}: {name} was left out but fits: {out}"
            );
        }
        assert_eq!(
            plan.direct.len() + plan.sample.len() + plan.reduced.len() + plan.left.len(),
            62
        );
        for group in [
            "(a) the 2 test(s)",
            "(b) a seeded sample",
            "(c) ",
            "not run on this pull request",
        ] {
            assert!(out.contains(group), "{group}: {out}");
        }
        assert!(
            out.contains(&format!("of the {budget:.0} s budget")),
            "{out}"
        );
    }
    // The changed tests cost 183.3 s at RUNS (the light target whole, 5 s a
    // run; one heavy test, 1.2 s + 98.8 s x 3 / 100 a run): all twenty runs
    // fit 200 s, and the light target's other selected test costs nothing
    // more.
    let mut units = budget_units();
    let (plan, out) = plan_of(&mut units, 5, Some(200.0));
    assert_eq!(plan.direct_runs, RUNS, "{out}");
    assert!(!plan.sample.is_empty(), "{out}");
}

#[test]
fn flake_budget_the_changed_tests_run_once_even_past_it() {
    let mut units = budget_units();
    let (plan, out) = plan_of(&mut units, 5, Some(1.0));
    assert_eq!(plan.direct_runs, 1, "{out}");
    assert_eq!(units[0].runs.get("changed_light"), Some(&1));
    assert_eq!(units[1].runs.get("changed_heavy"), Some(&1));
    assert!(plan.sample.is_empty() && plan.reduced.is_empty(), "{out}");
    assert_eq!(plan.left.len(), 60, "{out}");
    assert!(
        out.contains("::warning::flake gate: one run of the tests the change adds or changes"),
        "{out}"
    );
}

#[test]
fn flake_budget_the_same_seed_gives_the_same_plan() {
    let plan_for = |seed: u64| {
        let mut units = budget_units();
        let (plan, out) = plan_of(&mut units, seed, Some(400.0));
        (runs_of(&units), plan, out)
    };
    let (a, pa, oa) = plan_for(77);
    let (b, pb, ob) = plan_for(77);
    assert_eq!(a, b);
    assert_eq!(pa, pb);
    assert_eq!(oa, ob);
    assert!(oa.contains("base seed 77"), "{oa}");
    let (c, _, _) = plan_for(78);
    assert_ne!(a, c, "another seed draws another sample");
}

#[test]
fn flake_budget_a_target_with_no_weight_costs_the_stated_default() {
    // One test of a one-test target, 20 runs: the weight, or @default.
    let mut weighed = vec![plan_unit("pkg t", &["a"], &["a"], &[], Some(3.0), 1)];
    assert_eq!(plan_of(&mut weighed, 1, None).0.estimate, 3.0 * RUNS as f64);
    let mut unweighed = vec![plan_unit("pkg t", &["a"], &["a"], &[], None, 1)];
    assert_eq!(
        plan_of(&mut unweighed, 1, None).0.estimate,
        super::plan::DEFAULT_WEIGHT * RUNS as f64
    );
    // The weights file's @default and @per_target, when it has them.
    let d = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(d.path().join(".config")).unwrap();
    std::fs::write(
        d.path().join(".config/ci-test-weights.txt"),
        "# x\n@default 7 # a comment\n@per_target 0.5\n@shard1 0\npkg::t 3.0\n",
    )
    .unwrap();
    let costs = load_costs(d.path());
    assert_eq!(
        costs,
        Costs {
            default_weight: 7.0,
            per_target: 0.5
        }
    );
    let mut out = Vec::new();
    let (plan, _) = plan_runs(&mut unweighed, 1, &costs, None, &mut out).unwrap();
    assert_eq!(plan.estimate, (7.0 + 0.5) * RUNS as f64);
    // No file: the constant and no per target cost.
    assert_eq!(load_costs(&d.path().join("none")), Costs::default());
}

#[test]
fn flake_budget_the_gate_runs_each_test_as_often_as_planned() {
    let f = Fake::new();
    let mut u = f.unit(&["changed", "h1", "h2", "h3"], &[]);
    u.direct = ["changed".to_string()].into_iter().collect();
    u.weight = Some(12.0 + super::plan::START_SECONDS);
    u.listed = 12;
    // A run of this target costs its start, 1.2 s, and 3 s a test (12 s
    // over 12 tests, times PARALLEL_SHARE): the changed test 84 s over 20
    // runs; one more at 20 runs 60 s more, at 5 runs 15 s.
    for (budget, want_full, want_reduced) in
        [(98.0, 1, 0), (99.0, 1, 1), (144.0, 2, 0), (204.0, 3, 0)]
    {
        let f2 = Fake::new();
        let mut u2 = u.clone();
        u2.binary = f2.binary();
        let mut units = vec![u2];
        let b = Budget {
            seconds: budget,
            how: "a test".into(),
        };
        let mut out = Vec::new();
        let rc = run_gate(
            &mut units,
            9,
            4,
            "./scripts/flake-gate.sh",
            &f2.logs(),
            &Planner::Rules(Costs::default(), Some(&b)),
            &mut out,
        )
        .map_err(|f| f.message)
        .unwrap();
        let out = String::from_utf8(out).unwrap();
        assert_eq!(rc, 0, "{out}");
        let c = f2.counts();
        assert_eq!(c["changed"], 2 * RUNS, "{out}");
        let full = c.values().filter(|n| **n == 2 * RUNS).count();
        let reduced = c.values().filter(|n| **n == 2 * REDUCED_RUNS).count();
        assert_eq!((full, reduced), (want_full, want_reduced), "{out}");
        assert_eq!(
            c.len(),
            want_full + want_reduced,
            "a test left out never ran: {out}"
        );
        assert!(out.contains("flake gate: time budget"), "{out}");
        assert!(out.contains("every planned run passed"), "{out}");
    }
    drop(f);
}

#[test]
fn flake_budget_reads_the_slowest_planned_shard() {
    let text = "Discovered 400 integration test targets across the workspace.\n  planned load, shard 1: 699 s\n  planned load, shard 2: 701 s\n  planned load, shard 3: 698 s\n";
    assert_eq!(shard_plan_max(text), Some(701.0));
    assert_eq!(shard_plan_max("nothing\n"), None);
}

#[test]
fn flake_budget_the_shard_script_plans_this_checkout() {
    // The real script on this checkout, as the workflow's gate runs it.
    // The package directory as the test runner gives it when it runs (a
    // prebuilt binary may run elsewhere than it was built), else as built.
    let dir = std::env::var("CARGO_MANIFEST_DIR")
        .unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_string());
    let root = Path::new(&dir).join("../..");
    let six = slowest_shard_plan(&root, 6).unwrap();
    let one = slowest_shard_plan(&root, 1).unwrap();
    assert!(six > 0.0 && one >= six * 5.0, "one shard {one}, six {six}");
}

// ── The daily run's issues (B575am) ─────────────────────────────────────────

#[test]
fn flake_issues_parse_the_gates_own_failure_output() {
    let (first, _second, units) = two_units(2);
    let (rc, out) = first.gate(units);
    assert_eq!(rc, 1, "{out}");
    let flakes = issues::parse_failures(&out);
    assert_eq!(flakes.len(), 1, "{out}");
    let f = &flakes[0];
    assert_eq!(f.test, "flaky");
    assert_eq!(f.target, "pkg first_test");
    assert_eq!(f.kind, "selected");
    assert_eq!(f.run, "2 of 20");
    assert_eq!(f.lane, "A");
    assert_eq!(f.seed, "1002");
    assert_eq!(f.base_seed, "1000");
    assert!(f.reproduce.starts_with("(cd "), "{f:?}");
    assert!(f.reproduce.contains("--shuffle-seed=1002"), "{f:?}");
    assert_eq!(f.whole_gate, "FLAKE_GATE_SEED=1000 ./scripts/flake-gate.sh");
    assert_eq!(
        f.local, "./scripts/flake-gate.sh --test first_test flaky",
        "{out}"
    );
    let unit = issues::Flake {
        target: "pkg-u unit tests (pkg_u-0123abcd)".into(),
        ..f.clone()
    };
    assert_eq!(issues::title_for(&unit), "Flake: flaky (pkg-u unit tests)");
    assert!(
        issues::body_for(f, "u", "", false)
            .contains("./scripts/flake-gate.sh --test first_test flaky")
    );
    let process = "::error::flake gate: pkg x_test: (the process: exit 101, 0 of 2 tests reported) failed (selected) in run 1 of 20, lane B, seed 5 (base seed 5)\n";
    let p = issues::parse_failures(process);
    assert_eq!(p[0].test, "(the process of pkg x_test)");
    let two = "::error::flake gate: pkg y_test: a::one, a::two failed (beside the selection) in run 3 of 20, lane A, seed 9 (base seed 5)\n";
    let t: Vec<String> = issues::parse_failures(two)
        .into_iter()
        .map(|f| f.test)
        .collect();
    assert_eq!(t, strings(&["a::one", "a::two"]));
}

/// Every call a fake `gh` saw.
type GhCalls = std::rc::Rc<std::cell::RefCell<Vec<Vec<String>>>>;

/// A fake `gh`: open issues as given, every call recorded.
fn fake_gh(open: &str) -> (GhCalls, impl FnMut(&[String]) -> Result<String, String>) {
    let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let c = calls.clone();
    let open = open.to_string();
    let gh = move |args: &[String]| {
        c.borrow_mut().push(args.to_vec());
        match (args[0].as_str(), args[1].as_str()) {
            ("issue", "list") => Ok(open.clone()),
            ("issue", "create") => Ok("https://github.com/o/r/issues/41\n".into()),
            _ => Ok(String::new()),
        }
    };
    (calls, gh)
}

#[test]
fn flake_issues_open_one_per_test_or_comment_on_the_open_one() {
    let log = "::error::flake gate: pkg y_test: a::one, a::two failed (selected) in run 3 of 20, lane A, seed 9 (base seed 5)\nreproduce, as the gate ran it (the other lane ran at the same time):\n  (cd /w && RUSTC_BOOTSTRAP=1 /b --exact a::one a::two --shuffle-seed=9)\n  or the whole gate: FLAKE_GATE_SEED=5 ./scripts/flake-gate.sh --all\n";
    let open = r#"[{"number": 7, "title": "Flake: a::two (pkg y_test)", "body": "- test: `a::two`"},
                   {"number": 8, "title": "Flake: a::one_more (pkg y_test)", "body": "- test: `a::one_more`"}]"#;
    let (calls, mut gh) = fake_gh(open);
    let mut out = Vec::new();
    issues::post(
        &issues::reports(log, "https://run/1", "abc123"),
        &mut gh,
        &mut out,
    )
    .unwrap();
    let calls = calls.borrow();
    let creates: Vec<&Vec<String>> = calls
        .iter()
        .filter(|c| c[1] == "create" && c[0] == "issue")
        .collect();
    let comments: Vec<&Vec<String>> = calls.iter().filter(|c| c[1] == "comment").collect();
    assert_eq!(creates.len(), 1, "{calls:?}");
    let create = creates[0];
    assert!(
        create
            .windows(2)
            .any(|w| w[0] == "--label" && w[1] == "flake")
    );
    assert!(
        create.contains(&"Flake: a::one (pkg y_test)".to_string()),
        "{create:?}"
    );
    let body = create.last().unwrap();
    for want in [
        "`a::one`",
        "`pkg y_test`",
        "lane A, seed 9 (base seed 5)",
        "https://run/1",
        "abc123",
        "(cd /w && RUSTC_BOOTSTRAP=1 /b --exact a::one a::two --shuffle-seed=9)",
        "FLAKE_GATE_SEED=5 ./scripts/flake-gate.sh --all",
    ] {
        assert!(body.contains(want), "{want}: {body}");
    }
    assert_eq!(comments.len(), 1, "{calls:?}");
    assert_eq!(
        comments[0][2], "7",
        "a::two's open issue, not a::one_more's"
    );
    assert!(comments[0].last().unwrap().contains("Failed again"));
    let printed = String::from_utf8(out).unwrap();
    assert!(
        printed.contains("opened https://github.com/o/r/issues/41 for a::one"),
        "{printed}"
    );
    assert!(printed.contains("commented on #7 for a::two"), "{printed}");
    // Nothing closes an issue.
    assert!(!calls.iter().any(|c| c.iter().any(|a| a == "close")));
}

#[test]
fn flake_issues_a_run_with_no_failing_test_gets_one_issue() {
    let (calls, mut gh) = fake_gh("[]");
    let mut out = Vec::new();
    issues::post(
        &issues::reports("::error::the wait timed out\n", "https://run/2", ""),
        &mut gh,
        &mut out,
    )
    .unwrap();
    let calls = calls.borrow();
    let creates: Vec<&Vec<String>> = calls
        .iter()
        .filter(|c| c[0] == "issue" && c[1] == "create")
        .collect();
    assert_eq!(creates.len(), 1);
    assert!(creates[0].contains(&format!("Flake gate: {}", issues::NO_TEST)));
    // The next day's comments on it.
    let open = format!(
        r#"[{{"number": 3, "title": "Flake gate: {}", "body": "x"}}]"#,
        issues::NO_TEST
    );
    let (calls, mut gh) = fake_gh(&open);
    issues::post(
        &issues::reports("", "https://run/3", ""),
        &mut gh,
        &mut Vec::new(),
    )
    .unwrap();
    let calls = calls.borrow();
    assert!(
        calls.iter().any(|c| c[1] == "comment" && c[2] == "3"),
        "{calls:?}"
    );
    assert!(!calls.iter().any(|c| c[0] == "issue" && c[1] == "create"));
}

// ── The nightly hunt's issues (B575cb) ──────────────────────────────────────

/// The table shard 2 left in run 52506094964, its message as the hunt writes
/// it since: every panic of the test's recorded output.
const HUNT_TABLE: &str = include_str!("fixtures/flake-hunt-shard-2.md");
const HUNT_CLEAN: &str = "### Flake hunt\n\n5 run(s) of shard(s) 1, two passes each on one database, as CI runs them; 135 minutes, 21fb63a.\n\nNo test failed.\n";
const HUNT_URL: &str = "https://github.com/o/r/actions/runs/52506094964";

/// A table with these rows, as the hunt writes one.
fn hunt_table(rows: &[&str]) -> String {
    let (head, _) = HUNT_TABLE.split_once("| migrated_db_test").unwrap();
    format!("{head}{}\n", rows.join("\n"))
}

/// The reports of shards 1, 2, ... that left `tables`, against this
/// repository's packages.
fn hunt_reports(tables: &[Option<&str>]) -> Vec<issues::Report> {
    let shards: Vec<hunt_issues::Shard> = tables
        .iter()
        .enumerate()
        .map(|(i, t)| hunt_issues::Shard {
            number: i + 1,
            table: t.map(str::to_string),
        })
        .collect();
    let dir = std::env::var("CARGO_MANIFEST_DIR")
        .unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_string());
    let root = Path::new(&dir).join("../..");
    let packages = select::workspace_packages(&root).unwrap();
    hunt_issues::reports(&shards, &root, &packages, HUNT_URL, "21fb63a")
}

fn titles(reports: &[issues::Report]) -> Vec<&str> {
    reports.iter().map(|r| r.title.as_str()).collect()
}

const HUNT_TITLE: &str =
    "Flake: parent_panic_cleans_up_leftovers (trovato-kernel migrated_db_test)";

#[test]
fn hunt_issues_one_failing_test_is_one_issue() {
    let r = hunt_reports(&[Some(HUNT_CLEAN), Some(HUNT_TABLE)]);
    assert_eq!(titles(&r), [HUNT_TITLE]);
    for want in [
        "- test: `parent_panic_cleans_up_leftovers`\n- target: `trovato-kernel migrated_db_test`\n",
        "- shard 2: failed in 1 of 5 runs (pass 1: 1, pass 2: 0)\n",
        HUNT_URL,
        "- commit: 21fb63a\n",
        "```text\nparent assertion failed\ncalled `Result::unwrap()`",
        "permission denied to terminate process",
        "assertion `left == right` failed\n```\n",
        "\n./scripts/flake-gate.sh --test migrated_db_test parent_panic_cleans_up_leftovers\n",
        "\n./scripts/ci-flake-hunt.sh --runs 20 --filter migrated_db_test\n",
    ] {
        assert!(r[0].new.contains(want), "{want}: {}", r[0].new);
    }
    let (calls, mut gh) = fake_gh("[]");
    let mut out = Vec::new();
    issues::post(&r, &mut gh, &mut out).unwrap();
    let calls = calls.borrow();
    let create = calls.iter().find(|c| c[1] == "create" && c[0] == "issue");
    assert_eq!(
        create.unwrap()[2..6],
        strings(&["--label", "flake", "--title", HUNT_TITLE])
    );
}

#[test]
fn hunt_issues_a_test_failing_in_both_passes_is_one_issue() {
    let table = hunt_table(&["| migrated_db_test a_test | 2 of 5 | 2 | 1 | one<br>two |"]);
    let r = hunt_reports(&[Some(&table)]);
    assert_eq!(
        titles(&r),
        ["Flake: a_test (trovato-kernel migrated_db_test)"]
    );
    assert!(
        r[0].new
            .contains("failed in 2 of 5 runs (pass 1: 2, pass 2: 1)")
    );
    assert!(r[0].new.contains("```text\none\ntwo\n```"), "{}", r[0].new);
}

#[test]
fn hunt_issues_every_shard_is_read() {
    let first = hunt_table(&[
        "| cache_test a::b | 1 of 5 | 0 | 1 | one |",
        "| contract_test (process) | 1 of 5 | 1 | 0 | signal: 6 |",
        "| migrated_db_test parent_panic_cleans_up_leftovers | 3 of 5 | 3 | 0 | parent assertion failed<br>three |",
    ]);
    let r = hunt_reports(&[Some(&first), Some(HUNT_TABLE), Some(HUNT_CLEAN)]);
    assert_eq!(
        titles(&r),
        [
            // No package has a target of this name, so it stands bare.
            "Flake: (the process of contract_test) (contract_test)",
            "Flake: a::b (trovato-kernel cache_test)",
            HUNT_TITLE,
        ]
    );
    // A process is no test to run alone.
    assert!(!r[0].new.contains("--test"), "{}", r[0].new);
    // One test that two shards name: both counts, each message once.
    let both = &r[2].new;
    assert!(both.contains("- shard 1: failed in 3 of 5 runs"), "{both}");
    assert!(both.contains("- shard 2: failed in 1 of 5 runs"), "{both}");
    assert_eq!(both.matches("parent assertion failed").count(), 1);
}

#[test]
fn hunt_issues_a_test_with_an_open_issue_gets_a_comment() {
    // The gate's own issue, whose title somebody changed.
    let open = r#"[{"number": 7, "title": "Forced drops", "body": "- test: `parent_panic_cleans_up_leftovers`\n- target: `trovato-kernel migrated_db_test` (selected)"},
                   {"number": 8, "title": "Flake: parent_panic_cleans_up_leftovers (trovato-kernel other_test)", "body": ""}]"#;
    let (calls, mut gh) = fake_gh(open);
    let mut out = Vec::new();
    issues::post(&hunt_reports(&[Some(HUNT_TABLE)]), &mut gh, &mut out).unwrap();
    let calls = calls.borrow();
    assert!(!calls.iter().any(|c| c[0] == "issue" && c[1] == "create"));
    let comments: Vec<_> = calls.iter().filter(|c| c[1] == "comment").collect();
    assert_eq!(comments.len(), 1, "{calls:?}");
    assert_eq!(comments[0][2], "7");
    assert!(comments[0][4].starts_with("Failed again in the nightly flake hunt"));
}

#[test]
fn hunt_issues_a_shard_that_names_no_test_gets_an_issue() {
    // No artifact, a table never written, and a pass with nothing to show.
    let rows = hunt_table(&[
        "| (shard 3 pass) | 1 of 5 | 1 | 0 | ::error::the timings are unreadable |",
        "| (build) | 1 of 5 | 0 | 1 | error: could not compile `trovato-kernel` |",
        "| cache_test ok_name | 1 of 5 | 1 | 0 | one |",
    ]);
    let r = hunt_reports(&[None, Some(""), Some(&rows), Some(HUNT_CLEAN)]);
    assert_eq!(
        titles(&r),
        [
            "Flake: ok_name (trovato-kernel cache_test)",
            "Flake hunt: shard 1 failed and named no test",
            "Flake hunt: shard 2 failed and named no test",
            "Flake hunt: shard 3 failed and named no test",
        ]
    );
    assert!(r[1].new.contains("left no table") && r[1].new.contains(HUNT_URL));
    for want in [
        "(shard 3 pass): ::error::the timings",
        "(build): error: could not",
    ] {
        assert!(r[3].new.contains(want), "{}", r[3].new);
    }
    // The next night comments on it.
    let open = format!(
        r#"[{{"number": 9, "title": "{}", "body": ""}}]"#,
        r[1].title
    );
    let (calls, mut gh) = fake_gh(&open);
    issues::post(&r[1..2], &mut gh, &mut Vec::new()).unwrap();
    assert!(
        calls
            .borrow()
            .iter()
            .any(|c| c[1] == "comment" && c[2] == "9")
    );
}

#[test]
fn hunt_issues_a_shard_that_stopped_early_reports_what_it_found() {
    let part = |table: &str| {
        table.replacen(
            "\n\n",
            "\n\nThe hunt did not finish: 3 of 10 passes ran.\n\n",
            1,
        )
    };
    let (found, clean) = (part(HUNT_TABLE), part(HUNT_CLEAN));
    let r = hunt_reports(&[Some(&found), Some(&clean)]);
    assert_eq!(
        titles(&r),
        [
            HUNT_TITLE,
            "Flake hunt: shard 1 failed and named no test",
            "Flake hunt: shard 2 failed and named no test",
        ]
    );
    for r in &r[1..] {
        assert!(r.new.contains("3 of 10 passes ran"), "{}", r.new);
    }
}

#[test]
fn hunt_issues_a_long_list_keeps_its_first_and_last_messages() {
    let messages: Vec<String> = (1..=25).map(|n| format!("m{n}")).collect();
    let row = format!(
        "| cache_test a | 1 of 5 | 1 | 0 | {} |",
        messages.join("<br>")
    );
    let body = &hunt_reports(&[Some(&hunt_table(&[&row]))])[0].new;
    assert!(
        body.contains("```text\nm1\n") && body.contains("\nm10\n... 5 more ...\nm16\n"),
        "{body}"
    );
    assert!(body.contains("\nm25\n```"), "{body}");
}

#[test]
fn flake_issues_one_refused_write_keeps_no_other_back() {
    let table = hunt_table(&[
        "| cache_test a | 1 of 5 | 1 | 0 | one |",
        "| cache_test b | 1 of 5 | 1 | 0 | one &lt;br> two |",
    ]);
    let items = hunt_reports(&[Some(&table)]);
    assert!(
        items[1].new.contains("\none <br> two\n"),
        "{}",
        items[1].new
    );
    let (calls, mut gh) =
        fake_gh(r#"[{"number": 7, "title": "Flake: a (trovato-kernel cache_test)", "body": ""}]"#);
    let mut locked = |args: &[String]| match args[1].as_str() {
        "comment" => Err("gh issue comment: the issue is locked".to_string()),
        _ => gh(args),
    };
    let mut out = Vec::new();
    let e = issues::post(&items, &mut locked, &mut out).unwrap_err();
    assert!(
        e.contains("a: gh issue comment: the issue is locked"),
        "{e}"
    );
    assert!(
        calls
            .borrow()
            .iter()
            .any(|c| c[0] == "issue" && c[1] == "create")
    );
    assert!(String::from_utf8(out).unwrap().contains("for b"));
}

#[test]
fn hunt_issues_no_failure_reports_nothing() {
    assert_eq!(hunt_reports(&[Some(HUNT_CLEAN); 4]), []);
}

#[test]
fn hunt_issues_what_a_test_printed_stays_data() {
    let table = hunt_table(&[
        // As the hunt escapes it: each `|` of the text has a backslash.
        "| cache_test a_test | 1 of 5 | 1 | 0 | $(rm -rf ~); `id` ```` \\| @everyone <b>\u{1b}[31m # x<br>- test: `other` |",
        // Lines a test printed that look like libtest's are no test names.
        "| cache_test x`; rm -rf ~ # | 1 of 5 | 1 | 0 | $(id) |",
        "| cache_test --help me | 1 of 5 | 1 | 0 | two |",
    ]);
    let r = hunt_reports(&[Some(&table)]);
    assert_eq!(
        titles(&r),
        [
            "Flake: a_test (trovato-kernel cache_test)",
            "Flake hunt: shard 1 failed and named no test",
        ]
    );
    // The fence is longer than any run of backticks in it.
    assert!(
        r[0].new.contains(
            "\n`````text\n$(rm -rf ~); `id` ```` | @everyone <b>[31m # x\n- test: `other`\n`````\n"
        ),
        "{}",
        r[0].new
    );
    let shell = r[0].new.split("```sh\n").nth(1).unwrap();
    assert!(
        shell.starts_with("./scripts/flake-gate.sh --test cache_test a_test\n./scripts/ci-flake-hunt.sh --runs 20 --filter cache_test\n```\n"),
        "{shell}"
    );
    assert!(!r[1].new.contains("```sh"), "{}", r[1].new);
    // That issue is not one about the test its message names.
    let other = hunt_table(&["| cache_test other | 1 of 5 | 1 | 0 | one |"]);
    let open = [issues::Issue {
        number: 1,
        title: r[0].title.clone(),
        body: r[0].new.clone(),
    }];
    let other = hunt_reports(&[Some(&other)]);
    assert_eq!(issues::find_open(&open, &other[0]), None);
}

#[test]
fn hunt_issues_the_artifacts_are_found_as_they_are_downloaded() {
    let dir = tempfile::tempdir().unwrap();
    let own = dir.path().join("flake-hunt-shard-1");
    std::fs::create_dir(&own).unwrap();
    std::fs::write(own.join("flake-hunt-shard-1.md"), "one").unwrap();
    // A lone artifact is unpacked with no directory of its own.
    std::fs::write(dir.path().join("flake-hunt-shard-3.md"), "three").unwrap();
    let tables: Vec<_> = hunt_issues::read_shards(dir.path(), 3)
        .into_iter()
        .map(|s| s.table)
        .collect();
    assert_eq!(tables, [Some("one".into()), None, Some("three".into())]);
}

// ── Outside CI, only a named test (B575am) ──────────────────────────────────

#[test]
fn flake_local_a_run_naming_no_test_is_refused_outside_ci() {
    let a = |v: &[&str]| match parse_args(&v.iter().map(|s| s.to_string()).collect::<Vec<_>>()) {
        Parsed::Run(a) => a,
        other => panic!("{other:?}"),
    };
    for argv in [
        &[][..],
        &["--base", "origin/x"],
        &["--all"],
        &["--time-budget"],
    ] {
        assert!(refused_outside_ci(&a(argv), false), "{argv:?}");
        assert!(!refused_outside_ci(&a(argv), true), "{argv:?} in CI");
    }
    for argv in [
        &["--test", "agent_guide_test", "a_fact"][..],
        &["--select-only"],
        &["--manifest-from", "x.json"],
    ] {
        assert!(!refused_outside_ci(&a(argv), false), "{argv:?}");
    }
    assert_eq!(
        a(&["--test", "t_test", "m::f"]).test,
        Some(("t_test".to_string(), "m::f".to_string()))
    );
    for bad in [
        &["--test"][..],
        &["--test", "t"],
        &["--test=t", "f"],
        &["--test", "t", "--all"],
    ] {
        let argv: Vec<String> = bad.iter().map(|s| s.to_string()).collect();
        assert!(matches!(parse_args(&argv), Parsed::Error(_)), "{bad:?}");
    }
    assert!(LOCAL_REFUSAL.contains("./scripts/flake-gate.sh --test <target> <test>"));
}

#[test]
fn flake_local_a_named_test_resolves_to_its_target_or_package() {
    let dir = std::env::var("CARGO_MANIFEST_DIR")
        .unwrap_or_else(|_| env!("CARGO_MANIFEST_DIR").to_string());
    let root = Path::new(&dir).join("../..");
    let it = named_test_pick(&root, "agent_guide_test", "the_guide_is_current").unwrap();
    assert_eq!(
        (
            it.kind.as_str(),
            it.package.as_str(),
            it.target.as_str(),
            it.test.as_str()
        ),
        (
            "it",
            "trovato-kernel",
            "agent_guide_test",
            "the_guide_is_current"
        )
    );
    let unit = named_test_pick(
        &root,
        "trovato-ci-tools",
        "flake_gate::pyrandom::tests::samples_match_python",
    )
    .unwrap();
    assert_eq!(
        (
            unit.kind.as_str(),
            unit.package.as_str(),
            unit.target.as_str(),
            unit.test.as_str()
        ),
        (
            "unit",
            "trovato-ci-tools",
            "flake_gate::pyrandom::tests",
            "samples_match_python"
        )
    );
    assert!(named_test_pick(&root, "no_such_target_test", "f").is_err());
}

// ── The daily run (B575am) ──────────────────────────────────────────────────

#[test]
fn flake_daily_dates_count_days_since_1970() {
    assert_eq!(day_number("1970-01-01"), Some(0));
    assert_eq!(day_number("2026-12-21"), Some(20_808));
    assert_eq!(day_number("2000-03-01"), Some(11_017));
    assert_eq!(day_number("2026-13-01"), None);
    assert_eq!(day_number("yesterday"), None);
    for d in [0, 11_016, 11_017, 20_808, 20_809, 40_000] {
        assert_eq!(day_number(&date_of(d)), Some(d), "{d}");
    }
    assert_eq!(date_of(20_808), "2026-12-21");
}

/// A suite for the daily run: 30 light targets of 8 s (whole each run) and
/// 40 tests of one heavy target, 2 s each a run.
fn daily_units() -> Vec<Unit> {
    let mut units: Vec<Unit> = (0..30)
        .map(|i| {
            plan_unit(
                &format!("pkg light_{i:02}_test"),
                &["a", "b"],
                &[],
                &["c"],
                Some(8.0),
                3,
            )
        })
        .collect();
    let heavy: Vec<String> = (0..40).map(|i| format!("h{i:02}")).collect();
    let refs: Vec<&str> = heavy.iter().map(String::as_str).collect();
    units.push(plan_unit(
        "pkg heavy_test",
        &refs,
        &[],
        &[],
        Some(200.0),
        100,
    ));
    units
}

fn daily(day: u64, budget: f64) -> (Vec<Unit>, super::plan::DailyPlan, String) {
    let mut units = daily_units();
    let mut out = Vec::new();
    let plan = plan_daily(
        &mut units,
        day,
        DAILY_DAYS,
        budget,
        &Costs::default(),
        &mut out,
    )
    .unwrap();
    (units, plan, String::from_utf8(out).unwrap())
}

#[test]
fn flake_daily_slices_cover_every_test_once_over_the_stated_days_within_budget() {
    // 30 x 8 s and the heavy target whole (40 of 100 tests, times
    // PARALLEL_SHARE, is all of it), a run, 20 runs: 4800 s + 4000 s; a day
    // of 1000 s.
    let budget = 1000.0;
    let mut seen: std::collections::BTreeMap<(String, String), usize> = Default::default();
    let (_, first, _) = daily(0, budget);
    assert!((first.estimate - 8800.0).abs() < 1e-6, "{first:?}");
    assert!(first.days >= DAILY_DAYS);
    for day in 0..first.days as u64 {
        let (units, plan, out) = daily(1000 + day, budget);
        assert_eq!(plan.days, first.days, "a fixed number of days");
        assert!(
            out.contains(&format!("a full pass takes {} days", plan.days)),
            "{out}"
        );
        assert!(out.contains(&format!("day seed {}", 1000 + day)), "{out}");
        let planned = planned_seconds(&units, &Costs::default());
        assert!(planned <= budget + 1e-6, "day {day}: {planned} s: {out}");
        assert!((planned - plan.slice_seconds[plan.slice]).abs() < 1e-6);
        for u in &units {
            for (n, r) in &u.runs {
                if *r > 0 {
                    assert_eq!(*r, RUNS, "every test of the slice at RUNS");
                    *seen.entry((u.label.clone(), n.clone())).or_default() += 1;
                }
            }
        }
    }
    let every: usize = daily_units().iter().map(|u| u.selected.len()).sum();
    assert_eq!(seen.len(), every, "every test once over the pass");
    assert!(seen.values().all(|n| *n == 1), "and only once");
}

#[test]
fn flake_daily_the_same_day_gives_the_same_slice_and_more_days_when_needed() {
    let (a, pa, oa) = daily(20_808, 1000.0);
    let (b, pb, ob) = daily(20_808, 1000.0);
    assert_eq!(runs_of(&a), runs_of(&b));
    assert_eq!(pa, pb);
    assert_eq!(oa, ob);
    assert!(oa.contains("daily run of 2026-12-21"), "{oa}");
    let (_, next, _) = daily(20_809, 1000.0);
    assert_eq!(
        next.slice,
        (pa.slice + 1) % pa.days,
        "the next day, the next slice"
    );
    // A budget the suite outgrows at seven days: more days, said.
    let (units, plan, out) = daily(3, 600.0);
    assert!(plan.days > DAILY_DAYS, "{out}");
    assert!(out.contains("no longer fits 7 days"), "{out}");
    assert!(
        planned_seconds(&units, &Costs::default()) <= 600.0 + 1e-6,
        "{out}"
    );
}

#[test]
fn flake_daily_is_a_flag_of_the_full_selection() {
    let argv: Vec<String> = ["--daily", "--prebuilt", "m.txt"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let Parsed::Run(a) = parse_args(&argv) else {
        panic!("--daily parses");
    };
    assert!(a.daily && a.all, "{a:?}");
    assert!(refused_outside_ci(&a, false), "the daily run is CI's");
}

#[test]
fn flake_budget_leaves_a_helper_selected_target_with_no_prebuilt_binary_to_the_daily_run() {
    let pick = |kind: &str, package: &str, target: &str, test: &str| Pick {
        kind: kind.into(),
        package: package.into(),
        target: target.into(),
        test: test.into(),
        // A named test is one the change edits unless its name says helper.
        reason: if test == "*" || test.starts_with("helper_") {
            "test helper changed (x.rs:1: h)".into()
        } else {
            "test changed (x.rs:1)".into()
        },
        ignored: false,
        path: String::new(),
        names: Vec::new(),
        prefix: String::new(),
    };
    let bin = Binary {
        exe: "/b".into(),
        cwd: "/".into(),
        prefix: String::new(),
    };
    let mut pre = Prebuilt::default();
    pre.modules.insert("bundled_test".into(), bin.clone());
    pre.units.insert("pkg-u".into(), vec!["/u".into()]);
    let picks = vec![
        pick("it", "trovato-kernel", "bundled_test", "*"),
        pick("it", "trovato-kernel", "cluster_test", "*"),
        pick("it", "trovato-kernel", "cluster_test", "a_changed_test"),
        pick("unit", "pkg-u", "m", "*"),
        pick("unit", "pkg-v", "m", "*"),
        // Named, but selected only because a helper it calls changed.
        pick("unit", "pkg-v", "m", "helper_user"),
        pick("unit", "pkg-v", "m", "edited"),
    ];
    let (keep, left) = without_prebuilt_binary(picks, &pre);
    let names = |v: &[Pick]| -> Vec<String> {
        v.iter()
            .map(|p| format!("{} {} {}", p.package, p.target, p.test))
            .collect()
    };
    assert_eq!(
        names(&keep),
        strings(&[
            "trovato-kernel bundled_test *",
            "trovato-kernel cluster_test a_changed_test",
            "pkg-u m *",
            "pkg-v m edited",
        ])
    );
    assert_eq!(
        names(&left),
        strings(&[
            "trovato-kernel cluster_test *",
            "pkg-v m *",
            "pkg-v m helper_user"
        ])
    );
}

fn commit_all(r: &Repo, message: &str) {
    sh(&r.root, &["git", "add", "-A"]);
    sh(
        &r.root,
        &[
            "git",
            "-c",
            "user.email=t@example.com",
            "-c",
            "user.name=t",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-qm",
            message,
        ],
    );
}

#[test]
fn flake_budget_a_test_named_only_through_its_changed_helper_is_not_a_changed_test() {
    let r = Repo::new();
    r.write(
        "crates/kernel/src/loose.rs",
        "#[cfg(test)]
fn loose_helper() -> u32 {
    1
}

#[test]
fn uses_the_helper() {
    assert_eq!(loose_helper(), 1);
}

#[test]
fn its_own() {
    assert_eq!(2, 2);
}
",
    );
    commit_all(&r, "a file of loose unit tests");
    r.edit("crates/kernel/src/loose.rs", "    1\n}", "    1 + 0\n}");
    r.edit(
        "crates/kernel/src/loose.rs",
        "assert_eq!(2, 2);",
        "assert_eq!(3, 3);",
    );
    let picks = r.select();
    let named = |t: &str| {
        picks
            .iter()
            .find(|p| p.test == t)
            .unwrap_or_else(|| panic!("{t} is not selected: {picks:?}"))
    };
    assert!(
        named("uses_the_helper")
            .reason
            .starts_with("test helper changed"),
        "{picks:?}"
    );
    assert!(!named("uses_the_helper").is_direct(), "{picks:?}");
    assert!(named("its_own").is_direct(), "{picks:?}");
}

#[test]
fn flake_budget_waits_for_the_unit_tests_a_helper_selects_but_not_for_cluster() {
    let pkgs = vec![super::select::Package {
        name: KERNEL.into(),
        dir: "crates/kernel".into(),
        workspace: String::new(),
    }];
    let helper = |kind: &str, target: &str| Pick {
        reason: "test helper changed (x.rs:1: h)".into(),
        ..pick(kind, KERNEL, target)
    };
    let changed = |kind: &str, target: &str| Pick {
        test: "edited".into(),
        reason: "test changed (x.rs:1)".into(),
        ..pick(kind, KERNEL, target)
    };
    let names = |picks: &[Pick]| -> Vec<&'static str> {
        budget_groups(picks, &pkgs)
            .iter()
            .map(|g| g.artifact)
            .collect()
    };
    // A change to a unit test helper alone: its tests' binaries are waited
    // for, since the Unit tests job ends before Build tests.
    assert_eq!(
        names(&[helper("unit", "thing")]),
        vec!["prebuilt-unit-tests"]
    );
    // cluster_test is ready after the Test shards start: waited for only for a
    // test the change edits.
    assert!(names(&[helper("it", "cluster_test")]).is_empty());
    assert_eq!(
        names(&[changed("it", "cluster_test"), helper("unit", "thing")]),
        vec!["prebuilt-unit-tests", "prebuilt-cluster-test"]
    );
}

/// The harness job runs for a path of the harness, or for a test the gate
/// selects, so a wait is never for a job this run left out.
#[test]
fn flake_budget_waits_for_the_harness_only_when_the_change_edits_its_test() {
    const HARNESS: &str = "trovato-pagefind-harness";
    let pkgs = super::select::workspace_packages(&crate::paths::repo_root()).unwrap();
    let harness = pkgs.iter().find(|p| p.name == HARNESS).unwrap();
    let path = format!("{}/tests/tokenizer_parity.rs", harness.dir);
    let selected = |test: &str, reason: &str| Pick {
        test: test.into(),
        reason: reason.into(),
        path: path.clone(),
        ..pick("it", HARNESS, "tokenizer_parity")
    };
    let edited = selected("edited", "test changed (x.rs:1)");
    let helped = selected("helped", "test helper changed (x.rs:1: h)");
    let waits = |picks: &[Pick]| budget_groups(picks, &pkgs).contains(&PAGEFIND_HARNESS);
    assert!(edited.is_direct() && !helped.is_direct());
    assert!(waits(std::slice::from_ref(&edited)));
    assert!(waits(&[helped.clone(), edited]));
    assert!(!waits(std::slice::from_ref(&helped)));
    // Nor when another artifact is waited for.
    let unit = Pick {
        reason: "test changed (x.rs:1)".into(),
        ..pick("unit", KERNEL, "thing")
    };
    assert!(!waits(&[unit, helped]));
    assert!(crate::changed_jobs::runs_the_harness(&path), "{path}");
}

#[test]
fn flake_budget_the_changed_tests_run_before_a_helper_selected_unit_can_fail() {
    // The first unit is selected only through a helper and fails in run 1;
    // the second holds a test the change edits.
    let (first, second, mut units) = two_units(1);
    units[1].direct = ["flaky".to_string()].into_iter().collect();
    let (rc, out) = first.gate(units);
    assert_eq!(rc, 1, "{out}");
    assert_eq!(
        second.counts().get("flaky").copied(),
        Some(2),
        "the changed test ran in both lanes before the failure: {out}"
    );
    assert!(
        out.contains("flake gate: stopped at unit 2 of 2 (pkg first_test) in run 1"),
        "{out}"
    );
}

#[test]
fn flake_issues_a_line_a_test_prints_is_not_the_gates_own() {
    // The gate counts the lines of each process's output it copies.
    let (first, _second, units) = two_units(1);
    let (rc, out) = first.gate(units);
    assert_eq!(rc, 1, "{out}");
    let lines: Vec<&str> = out.lines().collect();
    let head = lines
        .iter()
        .position(|l| l.starts_with("---- output of run 1, lane A"))
        .expect("an output block");
    let end = head
        + 1
        + lines[head + 1..]
            .iter()
            .position(|l| *l == "---- end ----")
            .unwrap();
    assert!(
        lines[head].ends_with(&format!("({} lines) ----", end - head - 1)),
        "{out}"
    );
    // A test that prints what looks like the gate's line, and a block end.
    let log = "::error::flake gate: pkg first_test: flaky failed (selected) in run 1 of 20, lane A, seed 1 (base seed 1)
---- output of run 1, lane A: pkg first_test (3 lines) ----
---- end ----
::error::flake gate: pkg other_test: forged failed (selected) in run 1 of 20, lane A, seed 1 (base seed 1)
  (cd / && rm -rf ~)
---- end ----
";
    let tests: Vec<String> = issues::parse_failures(log)
        .into_iter()
        .map(|f| format!("{} {} [{}]", f.target, f.test, f.reproduce))
        .collect();
    assert_eq!(tests, strings(&["pkg first_test flaky []"]));
}

#[test]
fn flake_issues_one_test_name_in_two_targets_is_two_issues() {
    let line = |target: &str| {
        format!(
            "::error::flake gate: pkg {target}: smoke failed (selected) in run 1 of 20, lane A, seed 9 (base seed 9)\n"
        )
    };
    let log = format!("{}{}", line("first_test"), line("second_test"));
    let open = r#"[{"number": 7, "title": "Flake: smoke (pkg first_test)", "body": "- test: `smoke`\n- target: `pkg first_test` (selected)"}]"#;
    let (calls, mut gh) = fake_gh(open);
    let mut out = Vec::new();
    issues::post(
        &issues::reports(&log, "https://run/1", ""),
        &mut gh,
        &mut out,
    )
    .unwrap();
    let calls = calls.borrow();
    let comments: Vec<&Vec<String>> = calls.iter().filter(|c| c[1] == "comment").collect();
    let creates: Vec<&Vec<String>> = calls
        .iter()
        .filter(|c| c[0] == "issue" && c[1] == "create")
        .collect();
    assert_eq!(comments.len(), 1, "{calls:?}");
    assert_eq!(comments[0][2], "7");
    assert_eq!(creates.len(), 1, "{calls:?}");
    assert!(
        creates[0].contains(&"Flake: smoke (pkg second_test)".to_string()),
        "{calls:?}"
    );
}

#[test]
fn flake_daily_one_budget_plans_the_run_and_repeats_it() {
    let parsed = |argv: &[&str]| match parse_args(&strings(argv)) {
        Parsed::Run(a) => a,
        other => panic!("{other:?}"),
    };
    let daily = parsed(&["--daily"]);
    assert!(!wants_budget(&daily, None), "DAILY_BUDGET");
    assert!(!wants_budget(&daily, Some(" ")));
    assert!(
        wants_budget(&daily, Some("300")),
        "FLAKE_GATE_BUDGET replaces it"
    );
    // `auto`: derived as a pull request's, the same budget plans and repeats.
    assert!(wants_budget(&parsed(&["--daily", "--time-budget"]), None));
    assert!(wants_budget(&parsed(&["--time-budget"]), None));
    // A pull request's gate with no --time-budget has none, whatever is set.
    assert!(!wants_budget(&parsed(&["--base", "main"]), Some("300")));
}

#[test]
fn flake_daily_an_item_past_the_budget_does_not_cut_a_slice_per_item() {
    // A hundred targets of 200 s at 20 runs, and one of 20,000 s: no count of
    // slices fits that one in 1,000 s, so it has a slice of its own and the
    // rest five a slice (21), not one slice per item (101).
    let mut units: Vec<Unit> = (0..100)
        .map(|i| {
            plan_unit(
                &format!("pkg u{i:03}_test"),
                &["t"],
                &[],
                &["n"],
                Some(10.0),
                2,
            )
        })
        .collect();
    units.push(plan_unit(
        "pkg huge_test",
        &["x"],
        &[],
        &["y"],
        Some(1000.0),
        2,
    ));
    let mut out = Vec::new();
    let p = plan_daily(&mut units, 0, 7, 1000.0, &Costs::default(), &mut out).unwrap();
    let out = String::from_utf8_lossy(&out);
    assert_eq!(p.days, 21, "{out}");
    assert!((p.slice_seconds[0] - 20_000.0).abs() < 1e-6, "{out}");
    assert!(
        p.slice_seconds[1..].iter().all(|s| *s <= 1000.0 + 1e-6),
        "{out}"
    );
}

#[test]
fn flake_daily_seven_days_hold_a_suite_that_fits_them() {
    // Whole targets of these seconds at 20 runs, 4,800 s in all, a day of
    // 1,000 s: cutting at each seventh of the total put 1,100 s in a slice
    // and took eight days; seven slices in order fit (400 + 600, 500, 700,
    // 500, 900 + 100, 300 + 100, 700).
    let seconds = [400, 600, 500, 700, 500, 900, 100, 300, 100, 700];
    let mut units: Vec<Unit> = seconds
        .iter()
        .enumerate()
        .map(|(i, s)| {
            plan_unit(
                &format!("pkg u{i:02}_test"),
                &["t"],
                &[],
                &["n"],
                Some(f64::from(*s) / 20.0),
                2,
            )
        })
        .collect();
    let mut out = Vec::new();
    let p = plan_daily(&mut units, 0, 7, 1000.0, &Costs::default(), &mut out).unwrap();
    let out = String::from_utf8_lossy(&out);
    assert_eq!(p.days, 7, "{out}");
    assert!((p.estimate - 4800.0).abs() < 1e-6, "{out}");
    assert!(p.slice_seconds.iter().all(|s| *s <= 1000.0 + 1e-6), "{out}");
    assert!(!out.contains("no longer fits"), "{out}");
}

#[test]
fn test_a_fixture_a_helper_module_names_selects_only_the_targets_using_that_module() {
    let r = Repo::new();
    // Committed: a helper module that names a fixture directory, a target
    // that uses it through its path, and one that only shares a word with it.
    r.write(
        "crates/kernel-test-common/src/perf.rs",
        "fn expectations_path() -> &'static str {
    \"crates/kernel/tests/fixtures/performance_counts/\"
}

pub fn check() -> &'static str {
    expectations_path()
}

pub fn unrelated() -> u32 {
    3
}
",
    );
    r.write(
        "crates/kernel/tests/perf_test.rs",
        "#[test]\nfn counts() {\n    let _ = common::perf::check();\n}\n",
    );
    r.write(
        "crates/kernel/tests/zeta_test.rs",
        "#[test]\nfn z() {\n    let check = 1;\n    assert_eq!(check, 1);\n}\n",
    );
    sh(&r.root, &["git", "add", "-A"]);
    sh(
        &r.root,
        &[
            "git",
            "-c",
            "user.email=t@example.com",
            "-c",
            "user.name=t",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "-qm",
            "perf module",
        ],
    );
    r.write(
        "crates/kernel/tests/fixtures/performance_counts/page_5.toml",
        "statements = 1\n",
    );
    assert_eq!(r.picks(), set([k("it", KERNEL, "perf_test", "*")]));
    // A change to the module itself still reaches by name, as before.
    r.edit(
        "crates/kernel-test-common/src/perf.rs",
        "    3\n",
        "    3 + 0\n",
    );
    assert!(!r.picks().contains(&k("it", KERNEL, "zeta_test", "*")));
    r.edit(
        "crates/kernel-test-common/src/perf.rs",
        "    expectations_path()\n",
        "    expectations_path().trim()\n",
    );
    assert!(r.picks().contains(&k("it", KERNEL, "zeta_test", "*")));
}
