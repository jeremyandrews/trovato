//! Lasting growth of the tests' time opens an issue (B575ch).
//!
//! A test, a target or the suite over its time limit only warns up to its
//! blocking line (`scripts/ci-time-limits.sh`), so growth that lasts is
//! reported here instead: once a day, from the timings of the recent green
//! runs of `main`, one GitHub issue labelled [`LABEL`] for each whose *median*
//! is over its limit. One slow run opens nothing. An open issue of the same
//! title gets a comment only when the median has risen by a tenth or more
//! since it last gave one, and fewer than [`ENOUGH`] runs open nothing.
//!
//! ```text
//! ci-time-issues --values DIR --runs FILE --budgets FILE --repo-url URL [--over | --dry-run]
//! ```
//!
//! `DIR/<run>.tsv` is what `scripts/ci-time-budgets.sh values` printed of a
//! run, so what is judged here is what the gates measure. `FILE` names the
//! runs, `<run> <created> recent|kept` each: the medians come from the recent
//! ones, and the kept ones, further back, say what each took before. `--over`
//! only prints what is over, so a day with nothing over reads no history.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::io::Write;
use std::path::Path;

use crate::flake_gate::issues::{Gh, Issue, Label, Report, call_gh, post_as};

/// The label of every issue opened here.
pub const LABEL: Label = Label {
    name: "ci-time",
    color: "fbca04",
    description: "Tests that stay over their time limit on main",
};

/// The fewest runs a median is taken from.
pub const ENOUGH: usize = 3;

/// A rise worth a comment on an issue that is open, as a factor.
const RISE: f64 = 1.1;

/// A step in a series worth calling a slowdown, as a factor.
const STEP: f64 = 1.05;

/// How many of the targets that grew most the suite's issue lists.
const GROWN: usize = 10;

/// The days the suite's pace is taken over.
const PACE_DAYS: f64 = 14.0;

/// One run of `main` and what its gates measured.
#[derive(Clone, Debug, Default)]
pub struct Run {
    /// The run's id.
    pub id: String,
    /// When it was created, `2026-12-30T16:15:11Z`.
    pub created: String,
    /// Whether it is one of those the medians come from.
    pub recent: bool,
    /// `target` or `test` and the name, to the seconds and the limit.
    pub values: BTreeMap<(String, String), (f64, f64)>,
    /// Each target's part of the suite's total.
    pub costs: BTreeMap<String, f64>,
    /// The suite's total and where its gate warns.
    pub suite: (f64, f64),
}

/// The suite's numbers in the budgets file.
#[derive(Clone, Debug, PartialEq)]
pub struct Budget {
    /// The last `suite` line's seconds.
    pub baseline: f64,
    /// The first date that line gives, `2026-12-29`.
    pub since: String,
    /// `suite_cap`.
    pub cap: f64,
}

/// Reads one run's `values`. Every line must be one of its four kinds.
pub fn read_values(run: &mut Run, text: &str) -> Result<(), String> {
    for line in text.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        let number = |i: usize| -> Result<f64, String> {
            f.get(i)
                .and_then(|v| v.parse::<f64>().ok())
                .filter(|v| v.is_finite())
                .ok_or_else(|| format!("run {}: not a measured value: {line}", run.id))
        };
        match (f[0], f.len()) {
            ("target" | "test", 4) => {
                let value = (number(2)?, number(3)?);
                run.values
                    .insert((f[0].to_string(), f[1].to_string()), value);
            }
            ("cost", 3) => *run.costs.entry(f[1].to_string()).or_default() += number(2)?,
            ("suite", 4) => run.suite = (number(2)?, number(3)?),
            _ => return Err(format!("run {}: not a measured value: {line}", run.id)),
        }
    }
    if run.suite.0 <= 0.0 || run.values.is_empty() {
        return Err(format!("run {}: no timings", run.id));
    }
    Ok(())
}

/// The suite's baseline, its date and its cap, from `.config/ci-budgets.txt`.
pub fn read_budget(text: &str) -> Result<Budget, String> {
    let mut found = Budget {
        baseline: 0.0,
        since: String::new(),
        cap: 0.0,
    };
    for line in text.lines() {
        let mut words = line.split_whitespace();
        let name = words.next();
        let value = words.next().and_then(|v| v.parse::<f64>().ok());
        match (name, value) {
            (Some("suite"), Some(v)) => {
                found.baseline = v;
                found.since = line
                    .split(|c: char| !c.is_ascii_digit() && c != '-')
                    .find(|w| day(w).is_some())
                    .unwrap_or("")
                    .to_string();
            }
            (Some("suite_cap"), Some(v)) => found.cap = v,
            _ => {}
        }
    }
    if found.baseline <= 0.0 || found.cap <= 0.0 {
        return Err("the budgets file has no `suite` or no `suite_cap` line".to_string());
    }
    Ok(found)
}

/// Days since 1970-01-01 of `2026-12-30` or `2026-12-30T16:15:11Z`.
pub fn day(stamp: &str) -> Option<f64> {
    let (date, time) = stamp.split_once('T').unwrap_or((stamp, "00:00:00Z"));
    let numbers = |s: &str, by: char| -> Option<Vec<i64>> {
        s.split(by).map(|p| p.parse::<i64>().ok()).collect()
    };
    let d = numbers(date, '-')?;
    let t = numbers(time.trim_end_matches('Z'), ':')?;
    let (&[y, m, d], &[hh, mm, ss]) = (d.as_slice(), t.as_slice()) else {
        return None;
    };
    if !(1970..=9999).contains(&y) || !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Years that start in March, so that a leap day is a year's last.
    let (y, m) = if m > 2 { (y, m - 3) } else { (y - 1, m + 9) };
    let days = 365 * y + y / 4 - y / 100 + y / 400 + (153 * m + 2) / 5 + d - 1 - 719_468;
    Some(days as f64 + (hh * 3600 + mm * 60 + ss) as f64 / 86_400.0)
}

/// The median, `None` of nothing.
pub fn median(values: &[f64]) -> Option<f64> {
    let mut v = values.to_vec();
    v.sort_by(f64::total_cmp);
    let n = v.len();
    match n {
        0 => None,
        _ if n % 2 == 1 => Some(v[n / 2]),
        _ => Some((v[n / 2 - 1] + v[n / 2]) / 2.0),
    }
}

/// What a series took before it got slower.
#[derive(Clone, Debug, PartialEq)]
pub struct Before {
    /// The median of the runs before.
    pub median: f64,
    /// How many those are.
    pub runs: usize,
    /// The date of the first slower run.
    pub since: String,
}

/// The slowdown in `series`, `(created, seconds)` oldest first: the split into
/// two parts of [`ENOUGH`] runs or more that leaves each part closest to its
/// own mean, when the later part's median is higher by `STEP`.
pub fn slowdown(series: &[(String, f64)]) -> Option<Before> {
    let seconds: Vec<f64> = series.iter().map(|(_, s)| *s).collect();
    let spread = |part: &[f64]| {
        let mean = part.iter().sum::<f64>() / part.len() as f64;
        part.iter().map(|s| (s - mean).powi(2)).sum::<f64>()
    };
    let last = seconds.len().checked_sub(ENOUGH)?;
    let at = (ENOUGH..=last).min_by(|a, b| {
        let cost = |i: usize| spread(&seconds[..i]) + spread(&seconds[i..]);
        cost(*a).total_cmp(&cost(*b))
    })?;
    let before = median(&seconds[..at])?;
    (median(&seconds[at..])? >= before * STEP).then(|| Before {
        median: before,
        runs: at,
        since: date_of(&series[at].0),
    })
}

fn date_of(created: &str) -> String {
    created.split('T').next().unwrap_or(created).to_string()
}

/// One thing whose median is over its limit.
#[derive(Clone, Debug)]
pub struct Over {
    /// `target`, `test` or `suite`.
    pub kind: String,
    /// Its name, as the gates print it.
    pub name: String,
    /// Its median over the recent runs that ran it.
    pub median: f64,
    /// Its limit.
    pub limit: f64,
    /// Those runs' ids, newest first.
    pub runs: Vec<String>,
}

/// Everything whose median over the recent runs is over its limit, the suite
/// first. What ran in fewer than [`ENOUGH`] of them is left for later.
pub fn over(runs: &[Run]) -> Vec<Over> {
    let mut recent: Vec<&Run> = runs.iter().filter(|r| r.recent).collect();
    recent.sort_by(|a, b| b.created.cmp(&a.created));
    if recent.len() < ENOUGH {
        return Vec::new();
    }
    // The newest run's limit: every run is measured against today's file.
    let mut found = Vec::new();
    let mut check = |kind: &str, name: &str, got: Vec<(&Run, (f64, f64))>| {
        let seconds: Vec<f64> = got.iter().map(|(_, v)| v.0).collect();
        let (Some(m), Some(limit)) = (median(&seconds), got.first().map(|(_, v)| v.1)) else {
            return;
        };
        if seconds.len() >= ENOUGH && m > limit {
            found.push(Over {
                kind: kind.to_string(),
                name: name.to_string(),
                median: m,
                limit,
                runs: got.iter().map(|(r, _)| r.id.clone()).collect(),
            });
        }
    };
    check(
        "suite",
        "suite",
        recent.iter().map(|r| (*r, r.suite)).collect(),
    );
    let names: BTreeSet<&(String, String)> = recent.iter().flat_map(|r| r.values.keys()).collect();
    for key in names {
        let got = recent
            .iter()
            .filter_map(|r| r.values.get(key).map(|v| (*r, *v)))
            .collect();
        check(&key.0, &key.1, got);
    }
    found
}

/// The seconds of one thing in every run that measured it, oldest first.
fn series(runs: &[Run], kind: &str, name: &str) -> Vec<(String, f64)> {
    let key = (kind.to_string(), name.to_string());
    let mut all: Vec<(String, f64)> = runs
        .iter()
        .filter_map(|r| match kind {
            "suite" => Some((r.created.clone(), r.suite.0)),
            _ => r.values.get(&key).map(|v| (r.created.clone(), v.0)),
        })
        .collect();
    all.sort_by(|a, b| a.0.cmp(&b.0));
    all
}

/// Seconds a day the suite grew over the `PACE_DAYS` before its newest run:
/// the slope of the straight line through its totals. `None` over less than
/// two days, or fewer than [`ENOUGH`] runs.
pub fn pace(suite: &[(String, f64)]) -> Option<f64> {
    let points: Vec<(f64, f64)> = suite
        .iter()
        .filter_map(|(at, s)| Some((day(at)?, *s)))
        .collect();
    let newest = points.last()?.0;
    let points: Vec<(f64, f64)> = points
        .into_iter()
        .filter(|(at, _)| newest - at <= PACE_DAYS)
        .collect();
    if points.len() < ENOUGH || newest - points[0].0 < 2.0 {
        return None;
    }
    let n = points.len() as f64;
    let (mx, my) = (
        points.iter().map(|p| p.0).sum::<f64>() / n,
        points.iter().map(|p| p.1).sum::<f64>() / n,
    );
    let over = points.iter().map(|p| (p.0 - mx) * (p.1 - my)).sum::<f64>();
    let under = points.iter().map(|p| (p.0 - mx).powi(2)).sum::<f64>();
    Some(over / under)
}

/// The targets that grew, `(target, then, now)`, and the dates `then` is from.
type Growth = (Vec<(String, f64, f64)>, String);

/// The targets whose part of the suite grew most since the [`ENOUGH`] kept
/// runs nearest to the baseline's date. `None` when none is kept.
fn grown(runs: &[Run], since: &str) -> Option<Growth> {
    let from = day(since)?;
    let mut then: Vec<&Run> = runs.iter().filter(|r| !r.recent).collect();
    then.sort_by(|a, b| {
        let away = |r: &Run| day(&r.created).map_or(f64::MAX, |d| (d - from).abs());
        away(a).total_cmp(&away(b))
    });
    then.truncate(ENOUGH);
    let now: Vec<&Run> = runs.iter().filter(|r| r.recent).collect();
    let mut dates: Vec<String> = then.iter().map(|r| date_of(&r.created)).collect();
    dates.sort();
    dates.dedup();
    if dates.is_empty() {
        return None;
    }
    let of = |runs: &[&Run], name: &str| {
        let seconds: Vec<f64> = runs
            .iter()
            .filter_map(|r| r.costs.get(name).copied())
            .collect();
        median(&seconds).unwrap_or(0.0)
    };
    let names: BTreeSet<&String> = now.iter().flat_map(|r| r.costs.keys()).collect();
    let mut all: Vec<(String, f64, f64)> = names
        .into_iter()
        .map(|n| (n.clone(), of(&then, n), of(&now, n)))
        .filter(|(_, a, b)| b > a)
        .collect();
    all.sort_by(|x, y| (y.2 - y.1).total_cmp(&(x.2 - x.1)));
    all.truncate(GROWN);
    Some((all, dates.join(", ")))
}

/// The issue about `o`: its text when it is opened, and as a comment.
fn report(o: &Over, runs: &[Run], budget: &Budget, repo_url: &str) -> Report {
    let all = series(runs, &o.kind, &o.name);
    let what = match o.kind.as_str() {
        "suite" => "the suite of integration tests".to_string(),
        kind => format!("{kind} `{}`", o.name),
    };
    let reach = all.first().map(|(at, _)| date_of(at)).unwrap_or_default();
    let before = slowdown(&all);
    let mut facts = String::new();
    let _ = writeln!(facts, "- name: `{}`", o.name);
    let _ = writeln!(
        facts,
        "- median: {} s, over the {} newest green runs of `main` that ran it",
        exact(o.median),
        o.runs.len()
    );
    let _ = match o.kind.as_str() {
        "suite" => writeln!(
            facts,
            "- limit: {:.1} s, where the suite gate warns, over the {:.0} s baseline of {}",
            o.limit, budget.baseline, budget.since
        ),
        _ => writeln!(facts, "- limit: {:.1} s", o.limit),
    };
    let _ = match &before {
        Some(b) => writeln!(
            facts,
            "- before the slowdown: {:.1} s, the median of {} runs from {reach} on; slower since {}",
            b.median, b.runs, b.since
        ),
        None => writeln!(
            facts,
            "- before the slowdown: not known. The kept timings of it reach back to {reach} and show no step up in that time"
        ),
    };
    let links: Vec<String> = o
        .runs
        .iter()
        .map(|id| format!("[{id}]({repo_url}/actions/runs/{id})"))
        .collect();
    let _ = writeln!(facts, "- the runs: {}", links.join(", "));

    let mut more = String::new();
    if o.kind == "suite" {
        let _ = match pace(&all) {
            Some(p) if p > 0.0 => writeln!(
                more,
                "\nAt the pace of the last two weeks, {p:.0} s a day, the suite reaches its {:.0} s cap (`suite_cap`) in {:.0} days. Over the cap every pull request fails until tests are faster.",
                budget.cap,
                ((budget.cap - o.median) / p).max(0.0)
            ),
            Some(_) => writeln!(
                more,
                "\nThe suite did not grow over the last two weeks. Over its {:.0} s cap (`suite_cap`) every pull request fails until tests are faster.",
                budget.cap
            ),
            None => writeln!(
                more,
                "\nThe kept timings are too few to say how fast the suite grows. Over its {:.0} s cap (`suite_cap`) every pull request fails until tests are faster.",
                budget.cap
            ),
        };
        if let Some((targets, dates)) = grown(runs, &budget.since) {
            let _ = writeln!(
                more,
                "\nThe targets that grew most since the kept runs nearest to the baseline's date ({dates}), in seconds of the suite's total:\n\n| Target | Then | Now | More |\n| --- | --- | --- | --- |"
            );
            for (name, then, now) in targets {
                let then_text = if then > 0.0 {
                    format!("{then:.1}")
                } else {
                    "new".to_string()
                };
                let _ = writeln!(
                    more,
                    "| `{name}` | {then_text} | {now:.1} | {:.1} |",
                    now - then
                );
            }
        } else {
            more.push_str(
                "\nNo older timings are kept, so the targets that grew cannot be listed.\n",
            );
        }
    }
    let goal = match &before {
        Some(b) => format!(
            "The fix must bring the time back to {:.1} s or lower, what it took before the slowdown, not just under the limit.",
            b.median
        ),
        None => "The fix must bring the time back to what it took before it slowed down, or lower, not just under the limit; the runs of the pull requests that touched it say what that was.".to_string(),
    };
    let how = format!(
        "\n{goal} Joining tests with older ones, sharing setup and removing duplicates is preferred, as long as every behaviour that was checked is still checked. The pull request lists each test it removed or merged, with the test that now covers it.\n\ndocs/testing-ci.md, \"Lasting growth opens an issue\", says how this is measured.\n"
    );
    Report {
        name: match o.kind.as_str() {
            "suite" => "the suite".to_string(),
            kind => format!("{kind} {}", o.name),
        },
        title: match o.kind.as_str() {
            "suite" => "CI time: the suite is over its limit".to_string(),
            kind => format!("CI time: {kind} {} is over its limit", o.name),
        },
        named: None,
        new: format!(
            "On `main` the median time of {what} is over its limit. A time over a limit only warns up to its blocking line, so no pull request is red for it: this issue is where it gets fixed.\n\n{facts}{more}{how}"
        ),
        again: format!(
            "The median has risen by a tenth or more since this issue last gave one.\n\n{facts}{more}"
        ),
    }
}

/// The reports about everything over its limit in `runs`.
pub fn reports(runs: &[Run], budget: &Budget, repo_url: &str) -> Vec<Report> {
    over(runs)
        .iter()
        .map(|o| report(o, runs, budget, repo_url))
        .collect()
}

/// A median as an issue gives it, which the next one is compared with: every
/// digit of it, two values of thousandths halved at most.
fn exact(seconds: f64) -> String {
    let text = format!("{seconds:.4}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// The last `- median: <seconds> s` line of `text`.
fn last_median(text: &str) -> Option<f64> {
    text.lines().rev().find_map(|l| {
        l.strip_prefix("- median: ")?
            .split(' ')
            .next()?
            .parse()
            .ok()
            .filter(|m: &f64| m.is_finite() && *m > 0.0)
    })
}

/// Who the workflow's token comments as. No account can take a name in brackets.
const AUTHOR: &str = "github-actions[bot]";

/// Whether the report's median is a tenth or more over the last one the open
/// issue gave, in its body or a comment of [`AUTHOR`]'s: anyone may comment on
/// a public repository, and a median of theirs is none of ours. An issue that
/// gives none is told.
fn risen(issue: &Issue, item: &Report, gh: &mut Gh<'_>) -> Result<bool, String> {
    let text = gh(&[
        "api".into(),
        "--paginate".into(),
        format!(
            "repos/{{owner}}/{{repo}}/issues/{}/comments?per_page=100",
            issue.number
        ),
        "--jq".into(),
        ".[] | {login: .user.login, body: .body}".into(),
    ])?;
    // One object a comment, oldest first.
    let mut commented = None;
    for c in serde_json::Deserializer::from_str(&text).into_iter::<serde_json::Value>() {
        let c = c.map_err(|e| format!("gh api comments: {e}"))?;
        if c["login"] == AUTHOR {
            commented = c["body"].as_str().and_then(last_median).or(commented);
        }
    }
    let known = commented.or_else(|| last_median(&issue.body));
    Ok(match (known, last_median(&item.again)) {
        (Some(then), Some(now)) => now + 1e-9 >= then * RISE,
        _ => true,
    })
}

/// Opens an issue for each of `items`, or comments on the open one about it
/// when its median rose enough.
pub fn post(items: &[Report], gh: &mut Gh<'_>, out: &mut dyn Write) -> Result<(), String> {
    post_as(&LABEL, items, &mut risen, gh, out)
}

/// How the command is called.
const USAGE: &str = "usage: ci-time-issues --values DIR --runs FILE --budgets FILE --repo-url URL [--over | --dry-run]";

/// The runs `list` names, each with its values from `dir`.
pub fn read_runs(list: &str, dir: &Path) -> Result<Vec<Run>, String> {
    let mut runs = Vec::new();
    for line in list.lines().filter(|l| !l.trim().is_empty()) {
        let f: Vec<&str> = line.split_whitespace().collect();
        let &[id, created, which @ ("recent" | "kept")] = f.as_slice() else {
            return Err(format!("not `<run> <created> recent|kept`: {line}"));
        };
        if day(created).is_none() {
            return Err(format!("not a date: {line}"));
        }
        let mut run = Run {
            id: id.to_string(),
            created: created.to_string(),
            recent: which == "recent",
            ..Run::default()
        };
        let path = dir.join(format!("{id}.tsv"));
        let text =
            std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        read_values(&mut run, &text)?;
        runs.push(run);
    }
    Ok(runs)
}

/// The command line, as the binary runs it: returns the exit code.
pub fn main_with(argv: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let mut given: BTreeMap<&str, &str> = BTreeMap::new();
    let (mut only_over, mut dry) = (false, false);
    let mut args = argv.iter().map(String::as_str);
    while let Some(a) = args.next() {
        match a {
            "--over" => only_over = true,
            "--dry-run" => dry = true,
            "--values" | "--runs" | "--budgets" | "--repo-url" => {
                given.insert(a, args.next().unwrap_or(""));
            }
            _ => {
                let _ = writeln!(err, "{USAGE}");
                return 2;
            }
        }
    }
    let get = |k: &str| given.get(k).copied().filter(|v| !v.is_empty());
    let (Some(dir), Some(list), Some(budgets), Some(url)) = (
        get("--values"),
        get("--runs"),
        get("--budgets"),
        get("--repo-url"),
    ) else {
        let _ = writeln!(err, "{USAGE}");
        return 2;
    };
    let read = || -> Result<(Vec<Run>, Budget), String> {
        let file = |p: &str| std::fs::read_to_string(p).map_err(|e| format!("{p}: {e}"));
        Ok((
            read_runs(&file(list)?, Path::new(dir))?,
            read_budget(&file(budgets)?)?,
        ))
    };
    let (runs, budget) = match read() {
        Ok(v) => v,
        Err(e) => {
            let _ = writeln!(err, "::error::ci-time-issues: {e}");
            return 1;
        }
    };
    if only_over {
        for o in over(&runs) {
            let _ = writeln!(
                out,
                "{} {} {:.1} s, limit {:.1} s",
                o.kind, o.name, o.median, o.limit
            );
        }
        return 0;
    }
    let recent = runs.iter().filter(|r| r.recent).count();
    if recent < ENOUGH {
        let _ = writeln!(
            out,
            "Only {recent} usable run(s) of main, and a median takes {ENOUGH}: no issue is opened."
        );
        return 0;
    }
    let items = reports(&runs, &budget, url);
    if items.is_empty() {
        let _ = writeln!(
            out,
            "No test, target or suite is over its limit in the median of {recent} runs of main."
        );
        return 0;
    }
    match post(&items, &mut |args: &[String]| call_gh(args, dry), out) {
        Ok(()) => 0,
        Err(e) => {
            let _ = writeln!(err, "::error::ci-time-issues: {e}");
            1
        }
    }
}

#[cfg(test)]
#[path = "time_issues_tests.rs"]
mod tests;
