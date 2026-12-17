//! The flake lint's cases, each against a made-up repository in its own
//! temporary directory. The case names are those of the Python tests they
//! replace.

#![allow(clippy::unwrap_used, clippy::expect_used)] // Test code: a failed unwrap is the test failing.

use super::run;

/// Runs the lint on a repository of `files` and the allowlist `allow`: the
/// exit code and the output. A fixture writes `SAY!(`, `ESAY!(` and `PG_EXT`
/// for `println!(`, `eprintln!(` and `pg_extension`, so this file holds no
/// skip or probe of its own for the lint to find.
fn lint(files: &[(&str, &str)], allow: &str) -> (i32, String) {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    std::fs::create_dir_all(root.join("scripts")).unwrap();
    std::fs::write(root.join("scripts/flake-lint-allowlist.txt"), allow).unwrap();
    for (path, text) in files {
        let p = root.join(path);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        let text = text
            .replace("ESAY!(", "eprintln!(")
            .replace("SAY!(", "println!(")
            .replace("PG_EXT", concat!("pg_", "extension"));
        std::fs::write(p, text).unwrap();
    }
    std::fs::create_dir_all(root.join("crates")).unwrap();
    let mut out = Vec::new();
    let rc = run(root, &mut out).unwrap();
    (rc, String::from_utf8(out).unwrap())
}

#[test]
fn test_a_skip_without_a_switch_fails() {
    let (rc, out) = lint(
        &[(
            "crates/k/tests/a_test.rs",
            r#"#[test]
fn t() {
    if std::env::var("X").is_err() {
        ESAY!("skipping: no X");
        return;
    }
}
"#,
        )],
        "",
    );
    assert_eq!(rc, 1, "{out}");
    assert!(out.contains("a skip with no requirement switch"), "{out}");
}

#[test]
fn test_a_skip_with_a_switch_or_a_requiring_helper_passes() {
    let (rc, out) = lint(
        &[
            (
                "crates/k/tests/a_test.rs",
                r#"#[test]
fn t() {
    if !found() {
        assert!(std::env::var_os("TROVATO_REQUIRE_X").is_none(), "X is required");
        SAY!("SKIPPED: no X");
        return;
    }
}
#[test]
fn u() {
    if !probe() {
        SAY!("skipped");
        return;
    }
}
"#,
            ),
            (
                "crates/kernel-test-common/src/lib.rs",
                r#"pub const REQUIRE_X_ENV: &str = "TROVATO_TEST_REQUIRE_X";
pub fn probe() -> bool {
    let required = std::env::var(REQUIRE_X_ENV).is_ok();
    let ok = query("SELECT 1 FROM PG_EXT WHERE extname = 'x'");
    assert!(ok || !required);
    ok
}
"#,
            ),
        ],
        "",
    );
    assert_eq!(rc, 0, "{out}");
}

#[test]
fn test_a_method_or_another_files_helper_named_like_a_requiring_one_does_not_count() {
    let (rc, out) = lint(
        &[
            (
                "crates/k/tests/b_test.rs",
                r#"fn store() { let _ = std::env::var_os("CI"); }
"#,
            ),
            (
                "crates/k/tests/a_test.rs",
                r#"#[test]
fn t() {
    flag.store(true);
    if !found() {
        SAY!("skipping");
        return;
    }
    store();
}
"#,
            ),
        ],
        "",
    );
    assert_eq!(rc, 1, "{out}");
}

#[test]
fn test_an_extension_probe_in_a_test_fails() {
    let (rc, out) = lint(
        &[(
            "crates/k/tests/a_test.rs",
            r#"async fn t(db: &Pool) {
    let has: bool = q("SELECT EXISTS(SELECT 1 FROM PG_EXT WHERE extname = 'vector')");
    if !has { return; }
}
"#,
        )],
        "",
    );
    assert_eq!(rc, 1, "{out}");
    assert!(out.contains("an extension probe"), "{out}");
}

#[test]
fn test_a_skip_in_a_test_module_declared_by_path_fails() {
    // `plan_cases.rs` is not named as test code: only the `#[cfg(test)]`
    // declaration makes it a test module.
    const CASES: &str = r#"#[test]
fn t() {
    if !q("SELECT 1 FROM PG_EXT WHERE extname = 'vector'") {
        return;
    }
}
"#;
    let (rc, out) = lint(
        &[
            (
                "crates/k/src/plan.rs",
                r#"pub fn plan() {}

#[cfg(test)]
#[path = "plan_cases.rs"]
mod tests;
"#,
            ),
            ("crates/k/src/plan_cases.rs", CASES),
        ],
        "",
    );
    assert_eq!(rc, 1, "{out}");
    assert!(out.contains("plan_cases.rs"), "{out}");
    assert!(out.contains("an extension probe"), "{out}");
    let (rc, out) = lint(
        &[
            ("crates/k/src/plan.rs", "pub fn plan() {}\n"),
            ("crates/k/src/plan_cases.rs", CASES),
        ],
        "",
    );
    assert_eq!(rc, 0, "undeclared, the file is not test code: {out}");
}

#[test]
fn test_an_allowlisted_line_passes_and_a_stale_entry_is_a_note() {
    let (rc, out) = lint(
        &[(
            "crates/k/tests/a_test.rs",
            "#[test]\nfn t() {\n    SAY!(\"skipping: no X\");\n}\n",
        )],
        "crates/k/tests/a_test.rs|skipping: no X # a reason\ncrates/k/src/gone.rs|x # gone\n",
    );
    assert_eq!(rc, 0, "{out}");
    assert!(out.contains("matches nothing now"), "{out}");
}

#[test]
fn an_allowlist_line_without_a_reason_is_refused() {
    let (rc, out) = lint(&[], "crates/k/tests/a_test.rs|skipping\n");
    assert_eq!(rc, 2, "{out}");
    assert!(out.contains("allowlist line needs"), "{out}");
}

#[test]
fn a_skip_anywhere_in_a_shared_helper_crate_is_test_code() {
    let (rc, out) = lint(
        &[(
            "crates/test-utils/examples/probe.rs",
            "fn main() {\n    SAY!(\"skipping: no X\");\n}\n",
        )],
        "",
    );
    assert_eq!(rc, 1, "{out}");
    assert!(
        out.contains("crates/test-utils/examples/probe.rs:2"),
        "{out}"
    );
}

#[test]
fn an_unreadable_file_fails_the_lint() {
    use std::os::unix::fs::PermissionsExt;
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    std::fs::create_dir_all(root.join("scripts")).unwrap();
    std::fs::write(root.join("scripts/flake-lint-allowlist.txt"), "").unwrap();
    let p = root.join("crates/k/tests/a_test.rs");
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(&p, "#[test]\nfn t() {}\n").unwrap();
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&p).is_ok() {
        // Running as root: nothing is unreadable.
        return;
    }
    let result = run(root, &mut Vec::new());
    std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
    let e = result.expect_err("an unreadable file passed unchecked");
    assert!(
        e.to_string()
            .contains("cannot read crates/k/tests/a_test.rs"),
        "{e}"
    );
}
