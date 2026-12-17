//! The flake lint: a test that skips where CI would report it green.
//!
//! ```text
//! ./scripts/flake-lint.sh
//! ```
//!
//! A test that skips when a service or extension is missing lets CI report
//! green for a test that never ran (B575k: pgvector was absent from CI's
//! database, so its tests skipped there and failed locally). Each skip site,
//! a `print!`, `println!`, `eprint!` or `eprintln!` whose message says
//! "skip", must sit in a function that names a requirement switch: an
//! environment variable `TROVATO_..._REQUIRE...` or `..._REQUIRE_...`, a
//! `REQUIRE_..._ENV` constant, a check of `CI`, or a call to a helper that
//! names one itself (`common::semantic::pgvector_available` is one). CI sets
//! the switch, so there the skip is a failure. And a probe for a PostgreSQL
//! extension (`pg_extension`, `pg_available_extensions`, `CREATE EXTENSION`,
//! `typname = 'vector'`) in test code must be in such a function too, so a
//! test cannot find an extension missing and return quietly. It reads the
//! source, not the data flow: a function that names a switch for some other
//! purpose passes.
//!
//! The other flake cause a reading of the source can see, a fixed path under
//! the system temporary directory, is scripts/test-temp-paths-check.sh's
//! (B575m).
//!
//! Scope: the test code of every `.rs` file under crates/ and plugins/: test
//! files, the shared test helpers, `#[cfg(test)]` modules and the files a
//! parent declares as one. A line that must stay is listed in
//! scripts/flake-lint-allowlist.txt as `<path>|<text on the line> # reason`;
//! an entry that matches nothing is reported, not failed. Exit 1 on a
//! finding, 2 on an allowlist line that is not of that form, 0 otherwise.
//! docs/testing-ci.md, "Tests that never flake", has the rules.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use crate::flake_gate::lex::{Item, Sources, code_only, innermost, parse_items, read_text};
use crate::pystr::{re, splitlines};

static REQUIRE_SWITCH: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r#"\bTROVATO_[A-Z0-9_]*REQUIRE[A-Z0-9_]*\b|\b[A-Z0-9_]*_REQUIRE_[A-Z0-9_]*\b|\bREQUIRE_[A-Z0-9_]*_ENV\b|\bvar(?:_os)?\s*\(\s*"CI"\s*\)"#,
    )
});
static PRINT_SKIP: LazyLock<Regex> =
    LazyLock::new(|| re(r#"(?i)\b(?:e?print(?:ln)?)!\s*\(\s*"[^"]*skip"#));
static EXTENSION_PROBE: LazyLock<Regex> = LazyLock::new(|| {
    re(r"(?i)pg_extension|pg_available_extensions|CREATE\s+EXTENSION|typname\s*=\s*'vector'")
});
static TEST_SRC_FILE: LazyLock<Regex> =
    LazyLock::new(|| re(r"/src/(?:.*/)?(?:tests|[a-z0-9_]+_tests?)\.rs$"));

const WHY: &str = "with no requirement switch: CI would report a test that never ran as green; \
fail when a TROVATO_..._REQUIRE... variable (set in CI) says the service must be there, \
or call a helper that does (common::semantic::pgvector_available)";

const ALLOWLIST: &str = "scripts/flake-lint-allowlist.txt";

/// The shared test helper crates, whole (the gate's selection reads only
/// their `src/`).
const SHARED_HELPER_CRATES: [&str; 2] = ["crates/kernel-test-common/", "crates/test-utils/"];

fn is_shared(rel: &str) -> bool {
    SHARED_HELPER_CRATES.iter().any(|d| rel.starts_with(d))
}

/// Whether the whole file is test code: under a `tests/` directory, a shared
/// test helper, a `src/` file named as tests, or one its parent declares
/// under `#[cfg(test)]` (also by `#[path]`).
fn test_scope(src: &Sources, path: &str) -> bool {
    path.contains("/tests/")
        || is_shared(path)
        || TEST_SRC_FILE.is_match(path)
        || src.declared_test_module(path).cfg_test
}

/// One allowlist entry: path, text on the line, reason.
type Allowed = (String, String, String);

fn load_allowlist(root: &Path, out: &mut dyn Write) -> std::io::Result<Result<Vec<Allowed>, i32>> {
    let mut entries = Vec::new();
    let Ok(text) = read_text(&root.join(ALLOWLIST)) else {
        return Ok(Ok(entries));
    };
    for line in splitlines(&text) {
        if line.trim().is_empty() || line.trim_start().starts_with('#') {
            continue;
        }
        let (entry, reason) = line.split_once(" # ").unwrap_or((line, ""));
        let (path, text) = entry.split_once('|').unwrap_or((entry, ""));
        if reason.trim().is_empty() || text.is_empty() {
            writeln!(
                out,
                "::error::flake lint: allowlist line needs `<path>|<text> # reason`: {line}"
            )?;
            return Ok(Err(2));
        }
        entries.push((path.trim().into(), text.trim().into(), reason.trim().into()));
    }
    Ok(Ok(entries))
}

/// A call of one of `names` that is not a method call: `(?<![.\w])(?:\w+::)*(names)\s*\(`,
/// the lookbehind as a character that is not `.` or a word one before the
/// match, or the start of the text.
fn call_of(names: &BTreeSet<String>) -> Option<Regex> {
    if names.is_empty() {
        return None;
    }
    let alt: Vec<String> = names.iter().map(|n| regex::escape(n)).collect();
    Some(re(&format!(
        r"(?:^|[^.\w])(?:\w+::)*(?:{})\s*\(",
        alt.join("|")
    )))
}

/// The lines of an item, joined.
fn body(lines: &[&str], it: &Item) -> String {
    let a = it.start_line.saturating_sub(1).min(lines.len());
    let b = it.end_line.min(lines.len()).max(a);
    lines[a..b].join("\n")
}

/// Runs the lint on the repository at `root`; returns the exit code.
pub fn run(root: &Path, out: &mut dyn Write) -> std::io::Result<i32> {
    let mut files: Vec<String> = Vec::new();
    for d in ["crates", "plugins"] {
        for p in crate::paths::walk(&root.join(d)) {
            let abs = p.to_string_lossy();
            if abs.ends_with(".rs")
                && !abs.contains("/target/")
                && p.is_file()
                && let Ok(rel) = p.strip_prefix(root)
            {
                files.push(rel.to_string_lossy().into_owned());
            }
        }
    }
    files.sort();
    let mut sources: BTreeMap<String, String> = BTreeMap::new();
    for rel in files {
        // A file that cannot be read fails the lint rather than passing
        // unchecked.
        let text = read_text(&root.join(&rel))
            .map_err(|e| std::io::Error::new(e.kind(), format!("cannot read {rel}: {e}")))?;
        sources.insert(rel, text);
    }
    let src = Sources::new(root);

    // Helpers that name a requirement switch themselves: calling one counts.
    // A shared test helper's (crates/kernel-test-common, crates/test-utils)
    // from any file, any other file's only from that file; a call, never a
    // method call (`flag.store(..)` is not a helper named `store`).
    let mut requiring: BTreeSet<String> = BTreeSet::new();
    let mut requiring_local: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut parsed: BTreeMap<String, (String, Vec<Item>)> = BTreeMap::new();
    for (rel, text) in &sources {
        let code = code_only(text, true);
        // Items only where a check needs them: parsing every file is slow.
        let has_switch = REQUIRE_SWITCH.is_match(&code);
        let need = has_switch || PRINT_SKIP.is_match(&code) || EXTENSION_PROBE.is_match(&code);
        let items = if need { parse_items(text) } else { Vec::new() };
        if has_switch {
            let lines: Vec<&str> = code.split('\n').collect();
            for it in items.iter().filter(|it| it.kind == "fn") {
                if REQUIRE_SWITCH.is_match(&body(&lines, it)) {
                    if is_shared(rel) {
                        requiring.insert(it.name.clone());
                    } else {
                        requiring_local
                            .entry(rel.clone())
                            .or_default()
                            .insert(it.name.clone());
                    }
                }
            }
        }
        parsed.insert(rel.clone(), (code, items));
    }

    let mut findings: BTreeSet<(String, usize, String, String)> = BTreeSet::new();
    for (rel, text) in &sources {
        let Some((code, items)) = parsed.get(rel) else {
            continue;
        };
        if items.is_empty() {
            continue;
        }
        let lines: Vec<&str> = code.split('\n').collect();
        let raw: Vec<&str> = text.split('\n').collect();
        let cfg_test: Vec<&Item> = items
            .iter()
            .filter(|it| it.kind == "mod" && it.cfg_test)
            .collect();
        // Only a file with something to judge pays for the parent lookup.
        let in_tests = test_scope(&src, rel);
        let mut names = requiring.clone();
        if let Some(local) = requiring_local.get(rel) {
            names.extend(local.iter().cloned());
        }
        let helper_call = call_of(&names);
        let is_test_code = |n: usize| in_tests || cfg_test.iter().any(|m| m.holds(n));
        let requires = |n: usize| {
            let Some(f) = innermost(items.iter().filter(|it| it.kind == "fn"), n) else {
                return false;
            };
            let b = body(&lines, f);
            REQUIRE_SWITCH.is_match(&b) || helper_call.as_ref().is_some_and(|h| h.is_match(&b))
        };
        for (i, line) in lines.iter().enumerate() {
            let n = i + 1;
            let skip = PRINT_SKIP.is_match(line);
            if (skip || EXTENSION_PROBE.is_match(line)) && is_test_code(n) && !requires(n) {
                let what = if skip { "a skip" } else { "an extension probe" };
                let shown = raw.get(i).map_or("", |r| r.trim()).to_string();
                findings.insert((rel.clone(), n, shown, format!("{what} {WHY}")));
            }
        }
    }

    let allow = match load_allowlist(root, out)? {
        Ok(a) => a,
        Err(code) => return Ok(code),
    };
    let mut used: BTreeSet<usize> = BTreeSet::new();
    let mut bad = Vec::new();
    for f in &findings {
        let (rel, _, text, _) = f;
        match allow
            .iter()
            .position(|(p, t, _)| p == rel && text.contains(t.as_str()))
        {
            Some(hit) => {
                used.insert(hit);
            }
            None => bad.push(f),
        }
    }
    for (i, (p, t, _)) in allow.iter().enumerate() {
        if !used.contains(&i) {
            writeln!(
                out,
                "note: {ALLOWLIST}: `{p}|{t}` matches nothing now; remove it"
            )?;
        }
    }
    for (rel, n, text, why) in &bad {
        writeln!(
            out,
            "::error file={rel},line={n}::flake lint: {why}\n    {rel}:{n}: {text}"
        )?;
    }
    if !bad.is_empty() {
        writeln!(
            out,
            "flake lint: {} finding(s). The rules: docs/testing-ci.md, \"Tests that never flake\".",
            bad.len()
        )?;
        return Ok(1);
    }
    writeln!(
        out,
        "flake lint: {} files, no skip without a requirement switch ({} allowlisted line(s)).",
        sources.len(),
        used.len()
    )?;
    Ok(0)
}

#[cfg(test)]
mod tests;
