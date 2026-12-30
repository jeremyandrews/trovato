//! The nightly flake hunt's issues: after its shards, one report for each
//! test their tables name, in the form [`issues`](super::issues) opens or
//! comments on, and one for each shard that failed and named no test.
//!
//! ```text
//! flake-gate-issues --hunt DIR --shards N --run-url URL [--sha SHA] [--dry-run]
//! ```
//!
//! `DIR` holds the shards' artifacts as the workflow downloads them, each
//! with the table `scripts/ci-flake-hunt.sh` wrote. A shard whose table is
//! missing, or says it did not finish, stopped before it was done; what its
//! table has by then is reported too. The hunt job never turns the workflow red, so
//! the tables are all there is to go by.
//!
//! What a test printed is data: names are taken only when they look like
//! names, and messages go into a code fence longer than any they hold.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::issues::{Report, title_of};
use super::select::Package;
use crate::pystr::re;

/// The line of a table with no rows.
const NONE_FAILED: &str = "No test failed.";

/// How the line of a table starts whose hunt stopped before its last pass.
const UNFINISHED: &str = "The hunt did not finish: ";

/// The most messages of one test an issue shows, half of them the first and
/// half the last, as the one that matters is seldom in the middle.
const MESSAGES_MAX: usize = 20;

static TARGET: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9_-]+$"));
static TEST: LazyLock<Regex> = LazyLock::new(|| re(r"^[A-Za-z0-9_:]+$"));

/// One shard of the hunt and the table it left, if any.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Shard {
    /// Its number, from 1.
    pub number: usize,
    /// Its table, as Markdown.
    pub table: Option<String>,
}

/// One row of a table.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Row {
    /// `<target> <test>`, `<target> (process)`, `(build)` or `(shard K pass)`.
    what: String,
    /// `1 of 5`.
    runs: String,
    pass1: String,
    pass2: String,
    messages: Vec<String>,
}

/// The tables of shards 1 to `count` under `dir`, in a directory for each
/// artifact, or side by side as the download leaves a single one.
pub fn read_shards(dir: &Path, count: usize) -> Vec<Shard> {
    (1..=count)
        .map(|number| {
            let name = format!("flake-hunt-shard-{number}");
            let file = format!("{name}.md");
            let table = [dir.join(&name).join(&file), dir.join(&file)]
                .iter()
                .find_map(|path| std::fs::read(path).ok())
                .map(|bytes| String::from_utf8_lossy(&bytes).into_owned());
            Shard { number, table }
        })
        .collect()
}

/// The cells of a table's line. The hunt writes a `|` inside one as `\|`.
fn cells(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cell = String::new();
    let mut chars = line.trim().chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&'|') => {
                cell.push('|');
                chars.next();
            }
            '|' => out.push(std::mem::take(&mut cell).trim().to_string()),
            _ => cell.push(c),
        }
    }
    // Before the first `|` there is nothing.
    out.drain(..1.min(out.len()));
    out
}

fn rows(table: &str) -> Vec<Row> {
    table
        .lines()
        .filter(|line| line.starts_with("| "))
        .map(cells)
        .filter(|c| c.len() == 5 && c[0] != "Test" && !c[0].starts_with("---"))
        .map(|c| Row {
            what: c[0].clone(),
            runs: c[1].clone(),
            pass1: c[2].clone(),
            pass2: c[3].clone(),
            messages: c[4]
                .split("<br>")
                .map(|m| m.chars().filter(|c| !c.is_control()).collect::<String>())
                // The hunt's way to write one that a test printed.
                .map(|m| m.replace("&lt;br>", "<br>"))
                .collect(),
        })
        .collect()
}

/// `<package> <target>`, as the gate names a target, so that both comment on
/// one issue. A target's name is in one package only (the shard script
/// refuses two), the one with its file.
fn target_with_package(root: &Path, packages: &[Package], target: &str) -> String {
    packages
        .iter()
        .find(|p| {
            let tests = root.join(&p.dir).join("tests");
            tests.join(format!("{target}.rs")).is_file()
                || tests.join(target).join("main.rs").is_file()
        })
        .map_or_else(|| target.to_string(), |p| format!("{} {target}", p.name))
}

/// `lines` in a code fence that none of them can close.
fn fenced(lines: &[String]) -> String {
    let longest = lines
        .iter()
        .flat_map(|l| l.split(|c| c != '`').map(str::len))
        .max()
        .unwrap_or(0);
    let fence = "`".repeat(longest.max(2) + 1);
    let mut text = format!("{fence}text\n");
    let left_out = lines.len().saturating_sub(MESSAGES_MAX);
    let half = MESSAGES_MAX / 2;
    for (i, line) in lines.iter().enumerate() {
        if left_out > 0 && i == half {
            text.push_str(&format!("... {left_out} more ...\n"));
        }
        if left_out == 0 || i < half || i >= half + left_out {
            text.push_str(line);
            text.push('\n');
        }
    }
    text.push_str(&fence);
    text.push('\n');
    text
}

fn run_lines(run_url: &str, sha: &str) -> String {
    let commit = if sha.is_empty() {
        String::new()
    } else {
        format!("- commit: {sha}\n")
    };
    format!("- the run: {run_url}\n{commit}")
}

const WHERE_TO_READ: &str = "\ndocs/testing-ci.md, \"The flake hunt\", says how it runs; the run's `flake-hunt-shard-N` artifact holds the output of each pass that ran, if the job came as far as keeping it, for 30 days.\n";

/// What failed in one test or process, over every shard that names it.
#[derive(Default)]
struct Failure {
    /// The bare target.
    target: String,
    /// The bare test, or empty for a process.
    test: String,
    counts: Vec<String>,
    messages: Vec<String>,
}

fn failure_report(name: &str, target: &str, f: &Failure, run_url: &str, sha: &str) -> Report {
    let body = |head: &str| {
        let mut b = format!(
            "{head}\n\n- test: `{name}`\n- target: `{target}`\n{}{}",
            f.counts.concat(),
            run_lines(run_url, sha)
        );
        b.push_str(&format!(
            "\nThe first line of each distinct message, cut at 200 characters:\n\n{}",
            fenced(&f.messages)
        ));
        b.push_str("\nRepeat it on a machine of your own:\n\n```sh\n");
        if !f.test.is_empty() {
            b.push_str(&format!(
                "./scripts/flake-gate.sh --test {} {}\n",
                f.target, f.test
            ));
        }
        b.push_str(&format!(
            "./scripts/ci-flake-hunt.sh --runs 20 --filter {}\n```\n",
            f.target
        ));
        b.push_str(WHERE_TO_READ);
        b
    };
    Report {
        name: name.to_string(),
        title: title_of(name, target),
        named: Some((name.to_string(), target.to_string())),
        new: body("The nightly flake hunt on `main` found this test failing."),
        again: body("Failed again in the nightly flake hunt on `main`."),
    }
}

fn unnamed_report(shard: usize, why: &str, lines: &[String], run_url: &str, sha: &str) -> Report {
    let mut b = format!(
        "Shard {shard} of the nightly flake hunt on `main` failed for a reason that is no test's: {why}\n\n{}",
        run_lines(run_url, sha)
    );
    if !lines.is_empty() {
        b.push('\n');
        b.push_str(&fenced(lines));
    }
    b.push_str(WHERE_TO_READ);
    Report {
        name: format!("shard {shard}, which named no test"),
        title: format!("Flake hunt: shard {shard} failed and named no test"),
        named: None,
        new: b.clone(),
        again: b,
    }
}

/// The reports of a hunt: none when no test failed in any shard.
pub fn reports(
    shards: &[Shard],
    root: &Path,
    packages: &[Package],
    run_url: &str,
    sha: &str,
) -> Vec<Report> {
    // By target and name, so two shards that name one test make one report.
    let mut failures: BTreeMap<(String, String), Failure> = BTreeMap::new();
    let mut out = Vec::new();
    for shard in shards {
        let table = shard.table.as_deref().unwrap_or("");
        let rows = rows(table);
        let unfinished = table.lines().find(|l| l.starts_with(UNFINISHED));
        if rows.is_empty() && unfinished.is_none() {
            if !table.lines().any(|l| l == NONE_FAILED) {
                let why = "it left no table of results, so it stopped before the hunt was done (a setup step, a build, the time limit).";
                out.push(unnamed_report(shard.number, why, &[], run_url, sha));
            }
            continue;
        }
        let mut unnamed = Vec::new();
        for row in rows {
            let (target, test) = row.what.split_once(' ').unwrap_or((&row.what, ""));
            let process = test == "(process)";
            if !TARGET.is_match(target) || !(process || TEST.is_match(test)) {
                unnamed.extend(row.messages.iter().map(|m| format!("{}: {m}", row.what)));
                continue;
            }
            let full = target_with_package(root, packages, target);
            // As the gate names a process that died without naming a test.
            let name = if process {
                format!("(the process of {full})")
            } else {
                test.to_string()
            };
            let f = failures.entry((full, name)).or_default();
            f.target = target.to_string();
            f.test = if process {
                String::new()
            } else {
                test.to_string()
            };
            f.counts.push(format!(
                "- shard {}: failed in {} runs (pass 1: {}, pass 2: {})\n",
                shard.number, row.runs, row.pass1, row.pass2
            ));
            for m in row.messages {
                if !f.messages.contains(&m) {
                    f.messages.push(m);
                }
            }
        }
        if let Some(line) = unfinished {
            unnamed.insert(0, line.to_string());
        }
        if !unnamed.is_empty() {
            let why = if unfinished.is_some() {
                "it stopped before its last pass (a server, the time limit). What failed until then has issues of its own."
            } else {
                "a pass failed with no failing test to show for it."
            };
            out.push(unnamed_report(shard.number, why, &unnamed, run_url, sha));
        }
    }
    let mut named: Vec<Report> = failures
        .iter()
        .map(|((target, name), f)| failure_report(name, target, f, run_url, sha))
        .collect();
    named.append(&mut out);
    named
}
