//! The daily run's issues: when the scheduled full selection on `main`
//! fails, one GitHub issue labelled [`LABEL`] per failing test, naming the
//! test, its target, the lane, the seed and the command that reproduces it,
//! with a link to the run; a test an open issue of that label already names
//! gets a comment there instead.
//!
//! ```text
//! flake-gate-issues --log GATE_LOG --run-url URL [--sha SHA] [--dry-run]
//! ```
//!
//! It reads the gate's own output (the `::error::flake gate: ...` line of each
//! failing process and the `reproduce` lines after it) and talks to GitHub
//! through the `gh` CLI (`GH_TOKEN`, `GITHUB_REPOSITORY`). A failed run whose
//! log names no failing test (the gate stopped before its tests: an expired
//! artifact, a missing service) gets one issue of its own, by the same rule,
//! so a daily run that cannot run is not silent. It opens and comments on
//! issues only: it closes nothing, pushes nothing and changes no code.
//!
//! With `--hunt DIR` it does the same for the nightly flake hunt, from the
//! tables its shards wrote ([`super::hunt_issues`]).

use std::io::Write;
use std::path::Path;
use std::sync::LazyLock;

use regex::Regex;

use super::hunt_issues;
use super::select::workspace_packages;
use crate::pystr::re;

/// The label of every issue the daily run and the nightly hunt open.
pub const LABEL: &str = "flake";

/// A label an issue tool opens its issues under, made when it is missing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Label {
    /// Its name.
    pub name: &'static str,
    /// Its colour, six hexadecimal digits.
    pub color: &'static str,
    /// What GitHub shows beside it.
    pub description: &'static str,
}

/// [`LABEL`], as GitHub shows it.
const FLAKE: Label = Label {
    name: LABEL,
    color: "d93f0b",
    description: "A test the daily flake gate run found failing",
};

/// What an issue of a run that names no failing test is keyed by.
pub const NO_TEST: &str = "the daily flake gate run failed before any test failed";

/// The head of a failing process's output in the gate's log, with the count
/// of its lines that follow.
static OUTPUT_HEAD: LazyLock<Regex> =
    LazyLock::new(|| re(r"^---- output of run \d+, lane [AB]: .* \((\d+) lines\) ----$"));

static ERROR_LINE: LazyLock<Regex> = LazyLock::new(|| {
    re(
        r"^::error::flake gate: (.+?): (.+) failed \((selected|beside the selection)\) in run (\d+) of (\d+), lane ([AB]), seed (\d+) \(base seed (\d+)\)$",
    )
});

/// One failing test of the gate's output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Flake {
    /// The test's full name, or `(the process of <target>)` when the process
    /// failed without naming one.
    pub test: String,
    /// The unit label: `<package> <target>` or `<package> unit tests (<exe>)`.
    pub target: String,
    /// `selected` or `beside the selection`.
    pub kind: String,
    /// The run it failed in, and of how many.
    pub run: String,
    /// `A` or `B`.
    pub lane: String,
    /// The lane's seed.
    pub seed: String,
    /// The base seed of the whole gate.
    pub base_seed: String,
    /// The command that reproduces the process, as the gate printed it.
    pub reproduce: String,
    /// The command that repeats the whole gate.
    pub whole_gate: String,
    /// The command that runs the test alone on a machine of one's own.
    pub local: String,
}

/// Every failing test in the gate's output `log`, in order. The output of
/// the failing processes the gate copies into it is skipped by its stated
/// line count: what a test prints is never read as the gate's own line.
pub fn parse_failures(log: &str) -> Vec<Flake> {
    let lines: Vec<&str> = log.lines().collect();
    let mut out = Vec::new();
    let mut skip_to = 0;
    for (i, line) in lines.iter().enumerate() {
        if i < skip_to {
            continue;
        }
        if let Some(n) = OUTPUT_HEAD
            .captures(line.trim_end())
            .and_then(|m| m.get(1)?.as_str().parse::<usize>().ok())
        {
            skip_to = i + 1 + n;
            continue;
        }
        let Some(m) = ERROR_LINE.captures(line.trim_end()) else {
            continue;
        };
        let g = |k: usize| m.get(k).map_or("", |x| x.as_str()).to_string();
        let target = g(1);
        // The next lines: `reproduce ...:`, `  (cd ...)`, `  or the whole
        // gate: ...`, before the process's output starts.
        let after = |prefix: &str| {
            lines
                .iter()
                .skip(i + 1)
                .take(4)
                .take_while(|l| !l.starts_with("---- output of"))
                .find_map(|l| l.strip_prefix(prefix))
                .map(str::to_string)
                .unwrap_or_default()
        };
        let reproduce = after("  (cd ").to_string();
        let reproduce = if reproduce.is_empty() {
            reproduce
        } else {
            format!("(cd {reproduce}")
        };
        let whole_gate = after("  or the whole gate: ");
        let locals: Vec<String> = lines
            .iter()
            .skip(i + 1)
            .take(8)
            .take_while(|l| !l.starts_with("---- output"))
            .filter_map(|l| l.strip_prefix("  or on your machine, that test alone: "))
            .map(str::to_string)
            .collect();
        let tests: Vec<String> = if g(2).starts_with("(the process: ") {
            vec![format!("(the process of {target})")]
        } else {
            g(2).split(", ").map(str::to_string).collect()
        };
        for test in tests {
            let local = locals
                .iter()
                .find(|l| l.ends_with(&format!(" {test}")) || l.ends_with(&format!(" '{test}'")))
                .cloned()
                .unwrap_or_default();
            out.push(Flake {
                local,
                test,
                target: target.clone(),
                kind: g(3),
                run: format!("{} of {}", g(4), g(5)),
                lane: g(6),
                seed: g(7),
                base_seed: g(8),
                reproduce: reproduce.clone(),
                whole_gate: whole_gate.clone(),
            });
        }
    }
    out
}

/// An open issue of the label: its number, title and body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Issue {
    /// The issue number.
    pub number: u64,
    /// Its title.
    pub title: String,
    /// Its body.
    pub body: String,
}

/// The failing test's target without the unit test binary's hash, which
/// changes with every build: `<package> <target>` or `<package> unit tests`.
pub fn target_of(f: &Flake) -> String {
    match f.target.split_once(" unit tests (") {
        Some((pkg, _)) => format!("{pkg} unit tests"),
        None => f.target.clone(),
    }
}

/// The title of a new issue for `test`, which names its target too: two
/// targets may have tests of one name.
pub fn title_of(test: &str, target: &str) -> String {
    format!("Flake: {test} ({target})")
}

/// [`title_of`] a failing test of the gate.
pub fn title_for(f: &Flake) -> String {
    title_of(&f.test, &target_of(f))
}

/// What to open an issue about, or to say on the one that is open.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// What failed, for the line printed about it.
    pub name: String,
    /// The title of a new issue; an open one of this title is about the same.
    pub title: String,
    /// The test and its target (`<package> <target>`), by which an open issue
    /// of another title is found too.
    pub named: Option<(String, String)>,
    /// The body of a new issue.
    pub new: String,
    /// The comment on the open one.
    pub again: String,
}

/// The open issue of this test of this target: by its title, or by the
/// `test:` and `target:` lines of a body this tool wrote (the exact names in
/// backticks, so `a::b` does not match `a::b_more`).
pub fn find_open<'a>(issues: &'a [Issue], r: &Report) -> Option<&'a Issue> {
    issues.iter().find(|i| i.title == r.title).or_else(|| {
        let (test, target) = r.named.as_ref()?;
        let test = format!("- test: `{test}`");
        let target = format!("- target: `{target}`");
        issues.iter().find(|i| {
            // Before the first code fence: what a test printed is in one.
            let facts = i.body.split("```").next().unwrap_or("");
            facts.contains(&test) && facts.contains(&target)
        })
    })
}

/// The text of an issue's body, or of a comment that reports the failure
/// again.
pub fn body_for(f: &Flake, run_url: &str, sha: &str, again: bool) -> String {
    let head = if again {
        "Failed again in a flake gate run that reports issues (the daily run on `main`)."
    } else {
        "A flake gate run that reports issues (the daily run on `main`, a slice of the full selection) failed on this test."
    };
    let commit = if sha.is_empty() {
        String::new()
    } else {
        format!("- commit: {sha}\n")
    };
    let mut b = format!(
        "{head}\n\n- test: `{}`\n- target: `{}` ({})\n- binary: `{}`\n- run {}, lane {}, seed {} (base seed {})\n- the run: {run_url}\n{commit}",
        f.test,
        target_of(f),
        f.kind,
        f.target,
        f.run,
        f.lane,
        f.seed,
        f.base_seed
    );
    if !f.reproduce.is_empty() {
        b.push_str(&format!(
            "\nReproduce, as the gate ran it (the other lane ran at the same time):\n\n```sh\n{}\n```\n",
            f.reproduce
        ));
    }
    if !f.local.is_empty() {
        b.push_str(&format!(
            "\nOn a machine of your own, that test alone (20 runs, two lanes):\n\n```sh\n{}\n```\n",
            f.local
        ));
    }
    if !f.whole_gate.is_empty() {
        b.push_str(&format!(
            "\nOr the whole gate:\n\n```sh\n{}\n```\n",
            f.whole_gate
        ));
    }
    b.push_str(
        "\ndocs/testing-ci.md, \"The flake gate\", says how to read the failure; the job's `flake-gate-logs` artifact holds every process's output for seven days.\n",
    );
    b
}

/// The body of the issue of a failed run that names no failing test.
pub fn no_test_body(run_url: &str, sha: &str) -> String {
    let commit = if sha.is_empty() {
        String::new()
    } else {
        format!(" at {sha}")
    };
    format!(
        "The daily flake gate run on `main`{commit} failed, and its log names no failing test: `{NO_TEST}`. A step before the tests failed (the CI run's artifacts, a service, the selection): see the run, {run_url}.\n"
    )
}

/// What talks to GitHub: `gh` with these arguments, returning its stdout.
pub type Gh<'a> = dyn FnMut(&[String]) -> Result<String, String> + 'a;

/// Whether the open issue that covers a report is to get its comment. It may
/// ask GitHub more about the issue.
pub type Again<'a> = dyn FnMut(&Issue, &Report, &mut Gh<'_>) -> Result<bool, String> + 'a;

/// The open issues labelled `label`.
fn open_issues(label: &str, gh: &mut Gh<'_>) -> Result<Vec<Issue>, String> {
    let text = gh(&strings(&[
        "issue",
        "list",
        "--label",
        label,
        "--state",
        "open",
        "--limit",
        "500",
        "--json",
        "number,title,body",
    ]))?;
    let v: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("gh issue list: {e}"))?;
    Ok(v.as_array()
        .map(|a| {
            a.iter()
                .map(|i| Issue {
                    number: i["number"].as_u64().unwrap_or(0),
                    title: i["title"].as_str().unwrap_or("").to_string(),
                    body: i["body"].as_str().unwrap_or("").to_string(),
                })
                .collect()
        })
        .unwrap_or_default())
}

fn strings(a: &[&str]) -> Vec<String> {
    a.iter().map(|s| s.to_string()).collect()
}

/// The reports of the gate's output `log`: one for each failing test, or one
/// for a run that names none.
pub fn reports(log: &str, run_url: &str, sha: &str) -> Vec<Report> {
    let flakes = parse_failures(log);
    // One item per test of a target (both lanes, or several runs, may report
    // it), or one for a run that names no failing test.
    let mut items = Vec::new();
    if flakes.is_empty() {
        items.push(Report {
            name: NO_TEST.to_string(),
            title: format!("Flake gate: {NO_TEST}"),
            named: None,
            new: no_test_body(run_url, sha),
            again: no_test_body(run_url, sha),
        });
    }
    let mut seen = std::collections::BTreeSet::new();
    for f in &flakes {
        if seen.insert((target_of(f), f.test.clone())) {
            items.push(Report {
                name: f.test.clone(),
                title: title_for(f),
                named: Some((f.test.clone(), target_of(f))),
                new: body_for(f, run_url, sha, false),
                again: body_for(f, run_url, sha, true),
            });
        }
    }
    items
}

/// Opens an issue for each of `items`, or comments on the open one about it.
/// Tries them all; the error names those that failed.
pub fn post(items: &[Report], gh: &mut Gh<'_>, out: &mut dyn Write) -> Result<(), String> {
    post_as(&FLAKE, items, &mut |_, _, _| Ok(true), gh, out)
}

/// [`post`] under `label`, with a comment on an open issue only when `again`
/// says so.
pub fn post_as(
    label: &Label,
    items: &[Report],
    again: &mut Again<'_>,
    gh: &mut Gh<'_>,
    out: &mut dyn Write,
) -> Result<(), String> {
    let w = |out: &mut dyn Write, s: String| writeln!(out, "{s}").map_err(|e| e.to_string());
    // The label, once: an error only says it exists already.
    let _ = gh(&strings(&[
        "label",
        "create",
        label.name,
        "--color",
        label.color,
        "--description",
        label.description,
    ]));
    let issues = open_issues(label.name, gh)?;
    // One that GitHub refuses (a locked issue) keeps none of the others back.
    let mut refused = Vec::new();
    for item in items {
        let done = if let Some(i) = find_open(&issues, item) {
            again(i, item, gh).and_then(|wanted| {
                if !wanted {
                    return Ok(format!("#{} already covers {}", i.number, item.name));
                }
                gh(&[
                    "issue".into(),
                    "comment".into(),
                    i.number.to_string(),
                    "--body".into(),
                    item.again.clone(),
                ])
                .map(|_| format!("commented on #{} for {}", i.number, item.name))
            })
        } else {
            gh(&[
                "issue".into(),
                "create".into(),
                "--label".into(),
                label.name.into(),
                "--title".into(),
                item.title.clone(),
                "--body".into(),
                item.new.clone(),
            ])
            .map(|url| format!("opened {} for {}", url.trim(), item.name))
        };
        match done {
            Ok(line) => w(out, line)?,
            Err(e) => refused.push(format!("{}: {e}", item.name)),
        }
    }
    if refused.is_empty() {
        Ok(())
    } else {
        Err(format!("not reported: {}", refused.join("; ")))
    }
}

/// Runs `gh` with `args` and returns its stdout. With `dry` it only prints
/// them, and answers as GitHub does when nothing is open.
pub fn call_gh(args: &[String], dry: bool) -> Result<String, String> {
    if dry {
        let _ = writeln!(std::io::stderr(), "dry run: gh {}", args.join(" "));
        return Ok(if args.get(1).map(String::as_str) == Some("list") {
            "[]".into()
        } else {
            String::new()
        });
    }
    let o = std::process::Command::new("gh")
        .args(args)
        .output()
        .map_err(|e| format!("gh: {e}"))?;
    if o.status.success() {
        Ok(String::from_utf8_lossy(&o.stdout).into_owned())
    } else {
        Err(format!(
            "gh {} {}: {}",
            args.first().map_or("", String::as_str),
            args.get(1).map_or("", String::as_str),
            String::from_utf8_lossy(&o.stderr).trim()
        ))
    }
}

/// How the command is called.
const USAGE: &str = "usage: flake-gate-issues (--log GATE_LOG | --hunt DIR --shards N) --run-url URL [--sha SHA] [--dry-run]";

/// The command line, as the binary runs it: returns the exit code.
pub fn main_with(argv: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let mut log = None;
    let mut hunt = None;
    let mut shards = None;
    let mut run_url = None;
    let mut sha = String::new();
    let mut dry = false;
    let mut i = 0;
    while i < argv.len() {
        let a = argv[i].as_str();
        let next = argv.get(i + 1).cloned();
        match a {
            "--log" => log = next,
            "--hunt" => hunt = next,
            "--shards" => shards = next.and_then(|n| n.parse::<usize>().ok()),
            "--run-url" => run_url = next,
            "--sha" => sha = next.unwrap_or_default(),
            "--dry-run" => {
                dry = true;
                i += 1;
                continue;
            }
            _ => {
                let _ = writeln!(err, "{USAGE}");
                return 2;
            }
        }
        i += 2;
    }
    let Some(run_url) = run_url else {
        let _ = writeln!(err, "flake-gate-issues: --run-url is required\n{USAGE}");
        return 2;
    };
    let items = match (log, hunt, shards) {
        // A missing log is a run that stopped before the gate wrote one.
        (Some(log), None, None) => {
            let text = std::fs::read_to_string(&log).unwrap_or_default();
            reports(&text, &run_url, &sha)
        }
        (None, Some(dir), Some(n)) if n > 0 => {
            // Run in the checkout, whose packages hold the targets.
            let root = Path::new(".");
            let packages = match workspace_packages(root) {
                Ok(p) => p,
                Err(e) => {
                    let why = e.message.unwrap_or_default();
                    let _ = writeln!(err, "::error::flake-gate-issues: {why}");
                    return 1;
                }
            };
            let read = hunt_issues::read_shards(Path::new(&dir), n);
            hunt_issues::reports(&read, root, &packages, &run_url, &sha)
        }
        _ => {
            let _ = writeln!(err, "{USAGE}");
            return 2;
        }
    };
    if items.is_empty() {
        let _ = writeln!(out, "no test failed: nothing to report");
        return 0;
    }
    let mut gh_real = |args: &[String]| call_gh(args, dry);
    match post(&items, &mut gh_real, out) {
        Ok(()) => 0,
        Err(e) => {
            let _ = writeln!(err, "::error::flake-gate-issues: {e}");
            1
        }
    }
}
