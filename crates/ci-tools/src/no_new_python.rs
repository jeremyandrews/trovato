//! No new Python (B575u).
//!
//! New code is written in a compiled, typed language, whose compiler checks
//! it before it runs. The repository's Python files from before this
//! rule are on [`ALLOWED_PYTHON`], each with its reason; any other tracked
//! `*.py` file fails the check. An entry whose file is no longer tracked fails
//! it too, so the list only ever shrinks to what is still there.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

/// Tracked Python files that predate the rule, and why each may stay.
pub const ALLOWED_PYTHON: &[(&str, &str)] = &[
    (
        "assets/brand/gen_final.py",
        "the logo asset generator, run by hand to redraw the brand files; ships nothing",
    ),
    (
        "benchmarks/results/B5-73280b2c/scripts/summarize.py",
        "a frozen record of how the B5 benchmark results were summarized",
    ),
    (
        "benchmarks/results/B5-73280b2c/scripts/tables.py",
        "a frozen record of how the B5 baseline tables were made",
    ),
    (
        "benchmarks/results/B5-73280b2c/scripts/test_tables.py",
        "the tests of that frozen B5 tables script",
    ),
    (
        "benchmarks/search-visibility/measure.py",
        "the B248 search timing harness, run by hand against a seeded site",
    ),
    (
        "scripts/flake_gate.py",
        "the flake gate's selection and runner; a port to Rust is its own piece of work",
    ),
    (
        "scripts/flake_gate_test.py",
        "the flake gate's and flake lint's tests, which go with them",
    ),
    (
        "scripts/flake_lint.py",
        "the flake lint; a port to Rust is its own piece of work",
    ),
    (
        "scripts/lean-case-count.py",
        "the Lean workflow's case count guard, run where no Rust toolchain is set up",
    ),
    (
        "verification/scripts/checkers/run.py",
        "drives the Lean proof checkers under `lake env` in the Lean workflow",
    ),
];

/// The advice printed under the findings.
pub const ADVICE: &str = "Write it in Rust (crates/ci-tools holds the CI checks), or, for a file that \
truly must be Python, add it to ALLOWED_PYTHON in crates/ci-tools/src/no_new_python.rs with the reason.";

/// The findings for a list of tracked paths: one message per Python file not
/// on [`ALLOWED_PYTHON`], and one per entry that is no longer tracked.
pub fn findings<'a>(tracked: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let python: BTreeSet<&str> = tracked.into_iter().filter(|p| p.ends_with(".py")).collect();
    let mut out = Vec::new();
    for p in &python {
        if !ALLOWED_PYTHON.iter().any(|(a, _)| a == p) {
            out.push(format!("{p}: a new Python file"));
        }
    }
    for (a, _) in ALLOWED_PYTHON {
        if !python.contains(a) {
            out.push(format!(
                "ALLOWED_PYTHON names {a}, which is not tracked any more: remove it"
            ));
        }
    }
    out
}

/// Runs the check on the repository at `root`, as the command line does.
/// Returns the exit code: 0 clean, 1 a finding, 2 `git ls-files` failed.
pub fn run(
    root: &Path,
    out: &mut impl std::io::Write,
    err: &mut impl std::io::Write,
) -> std::io::Result<i32> {
    let listed = Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z"])
        .output();
    let stdout = match listed {
        Ok(o) if o.status.success() => o.stdout,
        Ok(o) => {
            writeln!(
                err,
                "git ls-files failed: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            )?;
            return Ok(2);
        }
        Err(e) => {
            writeln!(err, "cannot run git: {e}")?;
            return Ok(2);
        }
    };
    let text = String::from_utf8_lossy(&stdout);
    let found = findings(text.split('\0').filter(|p| !p.is_empty()));
    for f in &found {
        writeln!(out, "{}", crate::error_line(f))?;
    }
    if !found.is_empty() {
        writeln!(out, "{ADVICE}")?;
        return Ok(1);
    }
    writeln!(
        out,
        "no Python file outside the allowlist ({} allowed)",
        ALLOWED_PYTHON.len()
    )?;
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn allowed() -> Vec<&'static str> {
        ALLOWED_PYTHON.iter().map(|(p, _)| *p).collect()
    }

    #[test]
    fn the_allowlist_alone_passes() {
        let mut tracked = allowed();
        tracked.extend(["README.md", "scripts/x.sh"]);
        assert_eq!(findings(tracked), Vec::<String>::new());
    }

    #[test]
    fn a_new_python_file_fails() {
        let mut tracked = allowed();
        tracked.push("scripts/example.py");
        assert_eq!(findings(tracked), ["scripts/example.py: a new Python file"]);
    }

    #[test]
    fn a_stale_entry_fails() {
        let tracked: Vec<&str> = allowed()
            .into_iter()
            .filter(|p| *p != "scripts/flake_lint.py")
            .collect();
        assert_eq!(
            findings(tracked),
            [
                "ALLOWED_PYTHON names scripts/flake_lint.py, which is not tracked any more: remove it"
            ]
        );
    }

    #[test]
    fn every_entry_has_a_reason() {
        assert!(ALLOWED_PYTHON.iter().all(|(_, why)| !why.trim().is_empty()));
    }
}
