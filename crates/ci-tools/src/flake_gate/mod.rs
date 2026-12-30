//! The flake gate: the tests a change adds or changes prove stable before
//! merge.
//!
//! ```text
//! ./scripts/flake-gate.sh [--base REF] [--select-only] [--prebuilt MANIFEST]
//! ./scripts/flake-gate.sh --all [--select-only] [--prebuilt MANIFEST]
//! ./scripts/flake-gate.sh --time-budget ...            # fit to a time budget (a pull request)
//! FLAKE_GATE_SEED=<base seed> ./scripts/flake-gate.sh   # repeat a run's orders
//! ./scripts/flake-gate.sh --manifest-from CARGO_JSON    # manifest lines (CI)
//! ```
//!
//! Selection (by diff against the merge base of HEAD and REF, default
//! origin/main, working tree included):
//!
//! * A test function (`#[test]`, `#[tokio::test]` and every attribute whose
//!   path ends in `test`) with a changed line between its first attribute and
//!   its closing brace is selected.
//! * A changed line in an integration test file outside every test function
//!   (a helper, a static, a `use`, a macro) selects every test of that file.
//! * A changed line in a unit test module (`#[cfg(test)] mod`, a file its
//!   parent declares under `#[cfg(test)]` or by `#[path]` as a test module,
//!   or a file named `tests.rs` or `*_test(s).rs` under `src/`) outside every
//!   test function selects every test of that module; a changed item of a
//!   test only helper module also selects the unit tests of the package that
//!   use it.
//! * A file in a subdirectory of a `tests/` directory that targets include as
//!   a module (`mod agent_guide;`) counts as part of those targets.
//! * A changed item in a shared test helper (crates/kernel-test-common/src,
//!   crates/test-utils/src, `tests/common/`, a `tests/` module no target
//!   includes) selects every test of each integration test file that names
//!   the item or a helper item that, directly or not, uses it. A changed
//!   `use` there counts as the names it brings in.
//! * A changed fixture that is not Rust (a data file under a `tests/`
//!   directory, anything in a test plugin, plugins/test_*) selects every test
//!   of each file that names the file, a directory it is in, or the plugin.
//!   A shared helper that names one counts as changed, except a helper module
//!   of its own below the crate root (`perf.rs`, reached as `common::perf`):
//!   there the names are followed inside that module only, and select the
//!   files that use one through the module's path, so a common word in it
//!   (`check`) does not reach every test.
//! * Lines that are only whitespace or comments select nothing; a line of a
//!   string literal is code. Production code outside test modules selects
//!   nothing: the gate is about tests. Doc tests, the Playwright specs under
//!   tests/ and the scripts' own tests are not run by the gate.
//!
//! Run: each selected test runs [`RUNS`] (20) times. One run is two processes
//! at once (lanes A and B) of the binary that holds the test, both on the
//! same database, Redis and system temporary directory, as two local shard
//! lanes or two concurrent CI jobs on one machine would be. Each process runs
//! the selected tests of its target together with the target's other tests
//! (when the target's weight in .config/ci-test-weights.txt is at most
//! [`NEIGHBOUR_MAX_WEIGHT`] seconds), at the machine's parallelism
//! (--test-threads), in a shuffled order (libtest's --shuffle-seed, a seed
//! per lane and run, all derived from one printed base seed). Any failure in
//! any process fails the gate. The gate stops as soon as both lanes of the
//! unit that failed have exited, starting no further unit or run, and prints
//! the test, the run, the lane, the seed, the command that reproduces it and
//! the output.
//!
//! Full selection (`--all`, the workflow's manual dispatch with
//! `select=all`): whatever the diff, the selection a change to every line of
//! the shared test fixture gets ([`select::select_all`], by the rules above:
//! every test file that uses a shared helper, and the helper crates' own unit
//! tests), so the gate's state on `main` can be checked by hand. The sample,
//! the run counts and the seeds are those of any selection.
//!
//! Daily (`--daily`, the workflow's scheduled run): the full selection, cut
//! into [`DAILY_DAYS`] slices of at most [`DAILY_BUDGET`] (four hours) of
//! estimated test time ([`plan::plan_daily`]; more slices, with a warning,
//! only when one would pass it), and today's slice at [`RUNS`] runs: the day
//! number (days since 1970-01-01 of `FLAKE_GATE_DAY`, else today in UTC)
//! picks it and is the base seed, both printed. A failure opens or comments
//! on a `flake` issue for each failing test ([`issues`], the
//! `flake-gate-issues` binary).
//!
//! More than [`SAMPLE_CAP`] selected tests: a seeded sample of
//! [`SAMPLE_CAP`] runs [`RUNS`] times and the rest [`REDUCED_RUNS`] (5)
//! times; both lists are printed. With no time budget no test the selection
//! names runs fewer than [`REDUCED_RUNS`] times, and a selected test that
//! the binary does not list fails the gate rather than running zero times.
//!
//! Time budget (`--time-budget`, a pull request's gate): before the runs, the
//! selection's test time is estimated from .config/ci-test-weights.txt
//! ([`plan`]: a target's seconds are its two CI passes, which is one run of
//! two lanes; a process pair running `n` of the target's tests is charged
//! its start, [`plan::START_SECONDS`], and [`plan::PARALLEL_SHARE`] times
//! that share of the rest, at most all of it, plus `@per_target`; a target
//! with no weight, a unit test binary
//! among them, is charged `@default`, 10 s). The budget is
//! `FLAKE_GATE_BUDGET` seconds when set; else the planned load of the
//! slowest of `FLAKE_GATE_SHARDS` Test shards (`scripts/ci-test-shard.sh`'s
//! own partition, what that shard is expected to take on this commit) less
//! the seconds since `FLAKE_GATE_SETUP_SINCE` (when the CI run's tests were
//! ready); else [`BUDGET_FALLBACK`]. Within it, the plan is the one above.
//! Over it, in this order and never past it: (a) every test the change adds
//! or changes, [`RUNS`] times if all fit, else as many runs as fit and at
//! least one (the one plan that may pass the budget, with a warning, when a
//! single run of them does not fit); (b) of the tests selected only through
//! a changed helper or fixture, in an order drawn from the base seed
//! ([`pyrandom::PyRandom`]), up to [`SAMPLE_CAP`] that fit at [`RUNS`];
//! (c) the rest of them in that order, each that fits at [`REDUCED_RUNS`];
//! the rest do not run, and the daily run covers those of them the full
//! selection holds. "Changes" is [`Pick::is_direct`]: the test's own lines,
//! not a helper it calls; and in each run the units holding such a test run
//! first, so a failure elsewhere cannot keep them from running. The seed, the
//! estimate, the budget and how it was derived, and every group are
//! printed. There is no switch that skips a test or lowers [`RUNS`] or
//! [`REDUCED_RUNS`].
//!
//! Binaries: with --prebuilt (CI), the manifest `scripts/ci-test-shard.sh`
//! PREBUILD wrote, with the lines of the jobs that build the rest appended
//! (the unit tests, `cluster_test`, the Pagefind harness: [`PREBUILT_GROUPS`],
//! their lines written by `--manifest-from` from cargo's JSON messages); the
//! kernel's targets run from the bundle (one process per target, `--exact`
//! names), the rest from their own binaries. A binary the manifest does not
//! name, and every test without --prebuilt, is built here with
//! `cargo test --no-run`.
//!
//! Needs git and cargo for the selection; PostgreSQL and Redis
//! (DATABASE_URL, REDIS_URL) for a run that selected integration tests.
//! docs/testing-ci.md, "The flake gate", says how to read a failure.
//!
//! The source is read as text, not parsed ([`lex`]), and its regular
//! expressions are those the gate had when it was Python; where Python's
//! `re` and the `regex` crate differ (a lookbehind, the empty alternation, a
//! word character outside ASCII) the code says how it keeps Python's answer.

pub mod hunt_issues;
pub mod issues;
pub mod lex;
pub mod plan;
pub mod pyrandom;
pub mod run;
pub mod select;

#[cfg(test)]
mod tests;

use std::io::Write;
use std::path::{Path, PathBuf};

pub use plan::{
    Budget, Costs, DailyPlan, Plan, Planner, date_of, day_number, load_costs, plan_daily, plan_runs,
};
pub use run::{
    Binary, Logs, Prebuilt, Unit, cargo_artifacts, cargo_build, list_tests, load_manifest,
    load_weights, manifest_lines, plan_units, run_gate,
};
pub use select::{Pick, select, select_all};

/// How many times each selected test runs.
pub const RUNS: usize = 20;
/// How many times a selected test outside the sample runs.
pub const REDUCED_RUNS: usize = 5;
/// Past this many selected tests, a sample of this many runs [`RUNS`] times.
pub const SAMPLE_CAP: usize = 40;
/// The gate's time budget, seconds of test time in the weights' measure,
/// when `--budget` is given and the slowest Test shard's planned load cannot
/// be derived (no `FLAKE_GATE_SHARDS`, or `scripts/ci-test-shard.sh` did not
/// print its plan): about what the busiest of six shards plans (699 s on
/// B619a's weights) less two minutes of the gate's setup.
/// `FLAKE_GATE_BUDGET=<seconds>` overrides it, and the derived budget.
pub const BUDGET_FALLBACK: f64 = 600.0;
/// The daily run's test time, seconds (four hours), planned with the same
/// estimate; `FLAKE_GATE_BUDGET` overrides it. The full selection at
/// [`RUNS`] was about 25 hours (20 runs of 65 to 75 minutes, run
/// 50774764288), which no hosted job's six hours can hold.
pub const DAILY_BUDGET: f64 = 4.0 * 3600.0;
/// The days a full pass of the daily run takes: the full selection cut into
/// this many slices, one a day (25 hours over seven is about 3.6 a day,
/// inside [`DAILY_BUDGET`]); more only when a slice would pass the budget,
/// with a warning.
pub const DAILY_DAYS: usize = 7;
/// Seconds, the sum of a target's two CI passes (.config/ci-test-weights.txt):
/// a target at most this heavy runs whole beside its selected tests in every
/// run; a heavier one runs only its selected tests, so twenty runs of it stay
/// inside the gate's budget. About ten seconds a pass.
pub const NEIGHBOUR_MAX_WEIGHT: f64 = 20.0;

/// A group of test binaries an earlier job of the CI run builds and hands
/// the gate as an artifact, beside Build tests' `prebuilt-tests`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PrebuiltGroup {
    /// The artifact's name, and of its manifest (`target/ci-prebuilt/<name>.txt`).
    pub artifact: &'static str,
    /// The ci.yml job that builds and uploads it.
    pub job: &'static str,
}

/// The unit tests of the root workspace, from the Unit tests job.
pub const UNIT_TESTS: PrebuiltGroup = PrebuiltGroup {
    artifact: "prebuilt-unit-tests",
    job: "Unit tests",
};
/// `cluster_test`, from the Build tests job, which builds it after the shards'
/// artifact is up (`prebuilt-tests` leaves it out).
pub const CLUSTER_TEST: PrebuiltGroup = PrebuiltGroup {
    artifact: "prebuilt-cluster-test",
    job: "Build tests",
};
/// The Pagefind harness's own workspace, from the Pagefind Harness job.
pub const PAGEFIND_HARNESS: PrebuiltGroup = PrebuiltGroup {
    artifact: "prebuilt-pagefind-harness",
    job: "Pagefind Harness",
};
/// Every group, in the order the gate waits for them.
pub const PREBUILT_GROUPS: [PrebuiltGroup; 3] = [UNIT_TESTS, CLUSTER_TEST, PAGEFIND_HARNESS];

/// The groups beyond Build tests' artifact that `picks` need binaries from.
pub fn prebuilt_groups(picks: &[Pick], pkgs: &[select::Package]) -> Vec<PrebuiltGroup> {
    let ws = |name: &str| {
        pkgs.iter()
            .find(|p| p.name == name)
            .map(|p| p.workspace.as_str())
            .unwrap_or("")
    };
    let need = |g: &PrebuiltGroup| {
        picks.iter().any(|p| {
            let w = ws(&p.package);
            if *g == UNIT_TESTS {
                w.is_empty() && p.kind == "unit"
            } else if *g == CLUSTER_TEST {
                w.is_empty()
                    && p.kind == "it"
                    && p.package == "trovato-kernel"
                    && p.target == "cluster_test"
            } else {
                w == "crates/pagefind-harness"
            }
        })
    };
    PREBUILT_GROUPS
        .iter()
        .filter(|g| need(g))
        .copied()
        .collect()
}

/// The groups a gate with a time budget waits for: those the tests the
/// change adds or changes need, and the unit tests' whenever any pick needs
/// them, since the Unit tests job ends before Build tests does (about five
/// minutes before, on B575am's runs) and waiting costs nothing. `cluster_test`
/// and the Pagefind harness are ready after the Test shards start, so a target
/// selected only through a helper that needs them is left to the daily run.
pub fn budget_groups(picks: &[Pick], pkgs: &[select::Package]) -> Vec<PrebuiltGroup> {
    let direct: Vec<Pick> = picks.iter().filter(|p| p.is_direct()).cloned().collect();
    let mut groups = prebuilt_groups(&direct, pkgs);
    if !groups.contains(&UNIT_TESTS) && prebuilt_groups(picks, pkgs).contains(&UNIT_TESTS) {
        groups.insert(0, UNIT_TESTS);
    }
    groups
}

/// Why the gate stopped early: an exit code, and a message for stderr.
#[derive(Debug)]
pub struct Fail {
    /// The exit code.
    pub code: i32,
    /// Printed to stderr, when there is one.
    pub message: Option<String>,
}

impl Fail {
    /// Exit 1 with `message` on stderr.
    pub fn msg(message: String) -> Self {
        Fail {
            code: 1,
            message: Some(message),
        }
    }

    /// Exit `code`, everything already printed.
    pub fn code(code: i32) -> Self {
        Fail {
            code,
            message: None,
        }
    }
}

impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Self {
        Fail::msg(format!("flake gate: writing the output: {e}"))
    }
}

/// Prints the notes and the selection.
pub fn print_selection(
    picks: &[Pick],
    notes: &[String],
    out: &mut dyn Write,
) -> std::io::Result<()> {
    for n in notes {
        writeln!(out, "note: {n}")?;
    }
    if picks.is_empty() {
        writeln!(
            out,
            "flake gate: the change adds or changes no test; nothing to run."
        )?;
        return Ok(());
    }
    writeln!(
        out,
        "flake gate: the change selects {} test(s) or test group(s):",
        picks.len()
    )?;
    for p in picks {
        let what = if p.test == "*" {
            "every test"
        } else {
            p.test.as_str()
        };
        let where_ = if p.kind == "it" {
            p.target.clone()
        } else if p.target.is_empty() {
            "unit tests".to_string()
        } else {
            format!("unit tests {}", p.target)
        };
        let ign = if p.ignored { " (#[ignore])" } else { "" };
        writeln!(out, "  {} {where_}: {what}{ign}  [{}]", p.package, p.reason)?;
    }
    Ok(())
}

/// The command line: `--base REF`, `--all`, `--select-only`, `--prebuilt
/// MANIFEST`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Args {
    /// The ref the change is measured against (its merge base with HEAD).
    pub base: String,
    /// Select what a change to the whole shared test fixture selects,
    /// whatever the diff (`--base` is then unused).
    pub all: bool,
    /// Print the selection and stop.
    pub select_only: bool,
    /// Run from the binaries this PREBUILD manifest names.
    pub prebuilt: Option<String>,
    /// Fit the plan to a time budget ([`plan::plan_runs`]): what a pull
    /// request's gate does.
    pub time_budget: bool,
    /// `--daily`: the full selection's slice for today (`FLAKE_GATE_DAY`,
    /// `YYYY-MM-DD`, else today in UTC), every test of it at [`RUNS`], within
    /// [`DAILY_BUDGET`]: the scheduled run.
    pub daily: bool,
    /// `--test TARGET NAME`: that test alone, whatever the diff, the one run
    /// allowed outside CI (reproducing a failure CI's gate reported).
    pub test: Option<(String, String)>,
    /// Print the manifest lines of the test binaries in this file of cargo's
    /// JSON messages, and stop.
    pub manifest_from: Option<String>,
}

const USAGE: &str = "usage: flake-gate.sh [-h] [--base BASE] [--all] [--select-only] [--prebuilt PREBUILT] [--time-budget] [--daily] [--test TARGET NAME] [--manifest-from CARGO_JSON]";

const HELP: &str = "usage: flake-gate.sh [-h] [--base BASE] [--all] [--select-only] [--prebuilt PREBUILT] [--time-budget] [--daily] [--test TARGET NAME] [--manifest-from CARGO_JSON]

The flake gate (docs/testing-ci.md, \"The flake gate\").

options:
  -h, --help           show this help message and exit
  --base BASE          the ref the change is measured against (its merge base
                       with HEAD)
  --all                select what a change to the whole shared test fixture
                       selects, whatever the diff
  --select-only        print the selection and stop
  --prebuilt PREBUILT  run from the binaries this PREBUILD manifest names
  --time-budget        fit the plan to a time budget: FLAKE_GATE_BUDGET
                       seconds, else the slowest Test shard's planned load
                       (FLAKE_GATE_SHARDS shards) less the setup since
                       FLAKE_GATE_SETUP_SINCE, else the fallback
  --daily              the scheduled run: today's slice (FLAKE_GATE_DAY) of the
                       full selection, every test 20 times, within four hours
                       of estimated test time
  --test TARGET NAME   that test alone, at the full run count: the one use
                       outside CI, reproducing a failure CI's gate reported
                       (TARGET: the integration target, or the package of a
                       unit test)
  --manifest-from CARGO_JSON
                       print the prebuilt manifest lines of the test binaries
                       in this file of `cargo test --no-run
                       --message-format=json` output, and stop
";

/// What a run outside CI that names no test prints, exiting 2.
pub const LOCAL_REFUSAL: &str = "flake-gate.sh: the flake gate runs in CI, on the pull request (the Flake gate check), not on this machine.
Outside CI it runs only to reproduce a failure CI's gate reported, that test alone, at the full run count:

  ./scripts/flake-gate.sh --test <target> <test>

<target> is the integration target the failure names (`<package> <target>`), or the package of a unit test;
<test> is the test's name as the failure prints it. `--select-only` prints what CI's gate selects for this change.
";

/// Whether `args` asks for a run the gate refuses outside CI: one that names
/// no test (`--test`) and runs tests, the whole selection CI's gate runs.
pub fn refused_outside_ci(args: &Args, in_ci: bool) -> bool {
    !in_ci && args.test.is_none() && !args.select_only && args.manifest_from.is_none()
}

/// The pick `--test TARGET NAME` runs: an integration target of that name in
/// any package, else the unit tests of the package of that name (`NAME` a
/// module path, `a::b::f`, or the function alone).
pub fn named_test_pick(root: &Path, target: &str, name: &str) -> Result<Pick, String> {
    let pkgs = select::workspace_packages(root).map_err(|f| f.message.unwrap_or_default())?;
    let func = name.rsplit("::").next().unwrap_or(name).to_string();
    let modpath = name
        .rsplit_once("::")
        .map(|(m, _)| m.to_string())
        .unwrap_or_default();
    let found = select::all_integration_targets(root, &pkgs)
        .into_iter()
        .find(|t| t.name == target);
    let (kind, package, tgt, path) = match found {
        Some(t) => ("it", t.pkg.name.clone(), t.name.clone(), t.path.clone()),
        None => match pkgs.iter().find(|p| p.name == target) {
            Some(p) => ("unit", p.name.clone(), modpath, p.dir.clone()),
            None => {
                return Err(format!(
                    "flake gate: no integration target and no package is named {}",
                    crate::pystr::repr(target)
                ));
            }
        },
    };
    Ok(Pick {
        kind: kind.into(),
        package,
        target: tgt,
        test: func,
        reason: "named by --test".into(),
        ignored: false,
        path,
        names: Vec::new(),
        prefix: String::new(),
    })
}

/// `picks` split into those to run and those a budgeted gate leaves to the
/// daily run: a pick selected only through a helper whose binary the
/// prebuilt manifest `pre` does not hold. A test the change adds or changes
/// always runs, built here if need be.
pub fn without_prebuilt_binary(picks: Vec<Pick>, pre: &Prebuilt) -> (Vec<Pick>, Vec<Pick>) {
    picks.into_iter().partition(|p| {
        p.is_direct()
            || if p.kind == "it" {
                pre.modules.contains_key(&p.target)
                    || pre
                        .tests
                        .contains_key(&(p.package.clone(), p.target.clone()))
            } else {
                pre.units.contains_key(&p.package)
            }
    })
}

/// What parsing the command line decided.
#[derive(Debug, PartialEq, Eq)]
pub enum Parsed {
    /// Run with these arguments.
    Run(Args),
    /// Print this to stdout and exit 0 (`--help`).
    Help,
    /// Print this to stderr and exit 2.
    Error(String),
}

/// Parses the arguments as `argparse` did: `--opt value`, `--opt=value`, and
/// any unambiguous prefix of an option.
pub fn parse_args(argv: &[String]) -> Parsed {
    const LONG: [&str; 9] = [
        "--base",
        "--all",
        "--daily",
        "--select-only",
        "--prebuilt",
        "--time-budget",
        "--test",
        "--manifest-from",
        "--help",
    ];
    let mut args = Args {
        base: "origin/main".into(),
        ..Args::default()
    };
    let mut i = 0;
    let err = |m: String| Parsed::Error(format!("{USAGE}\nflake-gate.sh: error: {m}\n"));
    while i < argv.len() {
        let a = &argv[i];
        i += 1;
        if a == "-h" {
            return Parsed::Help;
        }
        if !a.starts_with("--") || a == "--" {
            return err(format!(
                "unrecognized arguments: {}",
                argv[i - 1..].join(" ")
            ));
        }
        let (flag, inline) = match a.split_once('=') {
            Some((f, v)) => (f, Some(v.to_string())),
            None => (a.as_str(), None),
        };
        let matches: Vec<&str> = if LONG.contains(&flag) {
            vec![flag]
        } else {
            LONG.iter()
                .copied()
                .filter(|l| l.starts_with(flag))
                .collect()
        };
        let opt = match matches.as_slice() {
            [one] => *one,
            [] => return err(format!("unrecognized arguments: {a}")),
            many => {
                return err(format!(
                    "ambiguous option: {flag} could match {}",
                    many.join(", ")
                ));
            }
        };
        match opt {
            "--help" => {
                if let Some(v) = inline {
                    return err(format!(
                        "argument -h/--help: ignored explicit argument '{v}'"
                    ));
                }
                return Parsed::Help;
            }
            "--select-only" | "--all" | "--time-budget" | "--daily" => {
                if let Some(v) = inline {
                    return err(format!("argument {opt}: ignored explicit argument '{v}'"));
                }
                match opt {
                    "--all" => args.all = true,
                    "--time-budget" => args.time_budget = true,
                    "--daily" => {
                        args.daily = true;
                        args.all = true;
                    }
                    _ => args.select_only = true,
                }
            }
            "--test" => {
                let two = (inline.is_none() && i + 1 < argv.len())
                    .then(|| (&argv[i], &argv[i + 1]))
                    .filter(|(t, n)| !t.starts_with('-') && !n.starts_with('-'));
                let Some((t, n)) = two else {
                    return err("argument --test: expected two arguments, TARGET NAME".into());
                };
                args.test = Some((t.clone(), n.clone()));
                i += 2;
            }
            _ => {
                let value = match inline {
                    Some(v) => v,
                    None if i < argv.len() && !argv[i].starts_with('-') => {
                        i += 1;
                        argv[i - 1].clone()
                    }
                    None => return err(format!("argument {opt}: expected one argument")),
                };
                if opt == "--base" {
                    args.base = value;
                } else if opt == "--manifest-from" {
                    args.manifest_from = Some(value);
                } else {
                    // An empty manifest path is no manifest, as before.
                    args.prebuilt = (!value.is_empty()).then_some(value);
                }
            }
        }
    }
    Parsed::Run(args)
}

/// A `FLAKE_GATE_SEED` value as the base seed, or `None` when it is not
/// one. The last lane's seed is the base plus `2 * RUNS - 1`, so a seed so
/// large that it would not fit libtest's u64 is refused here, where Python
/// passed it on and every process failed.
pub fn parse_seed(value: &str) -> Option<u64> {
    let s = value.parse::<u64>().ok()?;
    (value.bytes().all(|b| b.is_ascii_digit()) && s <= u64::MAX - (2 * RUNS as u64 - 1))
        .then_some(s)
}

/// The gate, as the command line runs it: returns the exit code.
pub fn main_with(argv: &[String], out: &mut dyn Write, err: &mut dyn Write) -> i32 {
    let args = match parse_args(argv) {
        Parsed::Run(a) => a,
        Parsed::Help => {
            let _ = write!(out, "{HELP}");
            return 0;
        }
        Parsed::Error(m) => {
            let _ = write!(err, "{m}");
            return 2;
        }
    };
    let in_ci = ["GITHUB_ACTIONS", "CI"]
        .iter()
        .any(|k| std::env::var(k).is_ok_and(|v| v == "true"));
    if refused_outside_ci(&args, in_ci) {
        let _ = write!(err, "{LOCAL_REFUSAL}");
        return 2;
    }
    let done = match &args.manifest_from {
        Some(json) => write_manifest(json, out),
        None => gate(&args, out),
    };
    match done {
        Ok(c) => c,
        Err(f) => {
            let _ = out.flush();
            if let Some(m) = f.message {
                let _ = writeln!(err, "{m}");
            }
            f.code
        }
    }
}

/// `--manifest-from`: the manifest lines of the test binaries cargo reported
/// in `json`, for the jobs that build them to hand the gate. Fails when it
/// names none, so a job that built nothing does not upload an empty manifest
/// the gate would trust. Run from the checkout's root where there is no git
/// repository: the self hosted runner builds in a copy of one (ci.yml, Build
/// tests).
fn write_manifest(json: &str, out: &mut dyn Write) -> Result<i32, Fail> {
    let text = std::fs::read_to_string(json).map_err(|e| Fail::msg(format!("{json}: {e}")))?;
    let cwd =
        std::env::current_dir().map_err(|e| Fail::msg(format!("the working directory: {e}")))?;
    let root = select::git(&cwd, &["rev-parse", "--show-toplevel"])
        .map_or_else(|_| cwd.clone(), |top| PathBuf::from(top.trim()));
    let lines = manifest_lines(&root, &cargo_artifacts(&text)?)?;
    if lines.is_empty() {
        return Err(Fail::msg(format!(
            "flake gate: {json} names no test executable"
        )));
    }
    for l in &lines {
        writeln!(out, "{l}")?;
    }
    Ok(0)
}

fn gate(args: &Args, out: &mut dyn Write) -> Result<i32, Fail> {
    let cwd =
        std::env::current_dir().map_err(|e| Fail::msg(format!("the working directory: {e}")))?;
    let root = PathBuf::from(select::git(&cwd, &["rev-parse", "--show-toplevel"])?.trim());
    if args.test.is_some() && args.all {
        return Err(Fail::msg(
            "flake gate: --test names the test; --all selects by the shared fixture. Give one"
                .into(),
        ));
    }
    let (picks, notes) = if let Some((target, name)) = &args.test {
        writeln!(
            out,
            "flake gate: the test named by --test, whatever the diff: {target} {name}"
        )?;
        let pick = named_test_pick(&root, target, name).map_err(Fail::msg)?;
        (vec![pick], Vec::new())
    } else if args.all {
        writeln!(
            out,
            "flake gate: full selection (--all): what a change to the whole shared test fixture selects"
        )?;
        select_all(&root)?
    } else {
        let merge_base = select::git(&root, &["merge-base", "HEAD", &args.base])?
            .trim()
            .to_string();
        writeln!(
            out,
            "flake gate: changes since {} (merge base of HEAD and {}), working tree included",
            merge_base.chars().take(12).collect::<String>(),
            args.base
        )?;
        select(&root, &merge_base)?
    };
    print_selection(&picks, &notes, out)?;
    if let Some(gh_out) = std::env::var_os("GITHUB_OUTPUT").filter(|v| !v.is_empty()) {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&gh_out)
            .map_err(|e| Fail::msg(format!("GITHUB_OUTPUT: {e}")))?;
        writeln!(f, "selected={}", picks.len())?;
        // The artifacts beyond Build tests' that the workflow waits for, a
        // line each, `<artifact> <job>`: the binaries of these picks that
        // earlier jobs of the CI run built.
        writeln!(f, "prebuilt<<PREBUILT_GROUPS_END")?;
        // With a time budget, not a group from a slow job (Cluster's is
        // about 27 minutes) only helper-selected tests need: waiting would
        // spend the whole budget ([`budget_groups`]).
        let pkgs = select::workspace_packages(&root)?;
        let groups = if args.time_budget {
            budget_groups(&picks, &pkgs)
        } else {
            prebuilt_groups(&picks, &pkgs)
        };
        for g in groups {
            writeln!(f, "{} {}", g.artifact, g.job)?;
        }
        writeln!(f, "PREBUILT_GROUPS_END")?;
    }
    if args.select_only || picks.is_empty() {
        return Ok(0);
    }
    let mut runnable: Vec<Pick> = picks
        .into_iter()
        .filter(|p| !(p.ignored && p.test != "*"))
        .collect();
    if args.time_budget
        && let Some(manifest) = &args.prebuilt
    {
        let pre = run::load_manifest(&root, manifest)?;
        let (keep, left) = without_prebuilt_binary(runnable, &pre);
        for p in &left {
            writeln!(
                out,
                "note: {} {}: selected through a helper, and the prebuilt manifest has no binary for it (the gate does not wait for that job on a pull request): left to the daily run",
                p.package,
                if p.kind == "it" {
                    p.target.as_str()
                } else {
                    "unit tests"
                }
            )?;
        }
        runnable = keep;
        if runnable.is_empty() {
            writeln!(
                out,
                "flake gate: every test selected is one only a helper selects, and none has a binary here: nothing runs on this pull request, all of it is left to the daily run."
            )?;
            return Ok(0);
        }
    }
    if runnable.is_empty() {
        writeln!(
            out,
            "flake gate: every selected test is #[ignore]; nothing to run."
        )?;
        return Ok(0);
    }
    if runnable.iter().any(|p| p.kind == "it") {
        for var in ["DATABASE_URL", "REDIS_URL"] {
            if std::env::var_os(var).is_none_or(|v| v.is_empty()) {
                writeln!(
                    out,
                    "::error::flake gate: {var} is not set, and the change selects integration tests, which need \
                     PostgreSQL and Redis (`docker compose up`; AGENTS.md, Commands)"
                )?;
                return Ok(1);
            }
        }
    }
    let seed_env = std::env::var("FLAKE_GATE_SEED").unwrap_or_default();
    let day = if args.daily {
        let given = std::env::var("FLAKE_GATE_DAY").unwrap_or_default();
        if given.trim().is_empty() {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() / 86_400)
        } else if let Some(d) = day_number(&given) {
            d
        } else {
            writeln!(
                out,
                "::error::flake gate: FLAKE_GATE_DAY must be a date, YYYY-MM-DD, not {}",
                crate::pystr::repr(&given)
            )?;
            return Ok(2);
        }
    } else {
        0
    };
    let seed: u64 = if seed_env.is_empty() && args.daily {
        // The day is the seed of the slice, and of the shuffles, so any
        // day's run repeats from its date alone.
        day
    } else if seed_env.is_empty() {
        use rand::Rng;
        rand::rngs::OsRng.gen_range(1..(1u64 << 31))
    } else {
        match parse_seed(&seed_env) {
            Some(s) => s,
            _ => {
                writeln!(
                    out,
                    "::error::flake gate: FLAKE_GATE_SEED must be the base seed a gate printed, a number, not {}",
                    crate::pystr::repr(&seed_env)
                )?;
                return Ok(2);
            }
        }
    };
    let threads = cpu_count();
    let mut units = plan_units(
        &root,
        &runnable,
        args.prebuilt.as_deref(),
        &mut cargo_build,
        out,
    )?;
    if let Some((_, name)) = &args.test {
        // A module path names one test where the function's name alone may
        // name several.
        for u in &mut units {
            if u.selected.iter().any(|n| n == name) {
                u.selected.retain(|n| n == name);
            }
            u.direct = u.selected.iter().cloned().collect();
        }
    }
    if units.is_empty() {
        writeln!(
            out,
            "::error::flake gate: the selection names tests, but none was found to run"
        )?;
        return Ok(1);
    }
    let mut rerun = vec!["./scripts/flake-gate.sh".to_string()];
    if let Some((target, name)) = &args.test {
        rerun.extend(["--test".into(), target.clone(), name.clone()]);
    } else if args.daily {
        rerun.insert(0, format!("FLAKE_GATE_DAY={}", date_of(day)));
        rerun.push("--daily".into());
    } else if args.all {
        rerun.push("--all".into());
    } else {
        rerun.extend(["--base".into(), args.base.clone()]);
    }
    if let Some(p) = &args.prebuilt {
        rerun.extend(["--prebuilt".into(), p.clone()]);
    }
    // The budget is taken now, the binaries listed (or built), so the setup
    // it subtracts is all of the gate's own.
    // The daily run's own budget is DAILY_BUDGET; FLAKE_GATE_BUDGET, or
    // --time-budget (derived as a pull request's), replaces it, resolved
    // here once for the plan and the rerun line alike.
    let budget = if wants_budget(args, std::env::var("FLAKE_GATE_BUDGET").ok().as_deref()) {
        match time_budget(&root, out)? {
            Ok(b) => {
                // The plan the budget made repeats only under the same budget.
                rerun.insert(0, format!("FLAKE_GATE_BUDGET={:.0}", b.seconds));
                rerun.push("--time-budget".into());
                Some(b)
            }
            Err(code) => return Ok(code),
        }
    } else {
        None
    };
    let rerun = if budget.is_some() || args.daily {
        // `FLAKE_GATE_BUDGET=n` stays an assignment, not a quoted word.
        format!("{} {}", rerun[0], crate::pystr::shlex_join(&rerun[1..]))
    } else {
        crate::pystr::shlex_join(&rerun)
    };
    let costs = load_costs(&root);
    let planner = if args.daily {
        if let Some(b) = &budget {
            writeln!(
                out,
                "flake gate: the daily run's budget is {:.0} s ({}), not DAILY_BUDGET's {DAILY_BUDGET:.0} s",
                b.seconds, b.how
            )?;
        }
        let budget = budget.as_ref().map_or(DAILY_BUDGET, |b| b.seconds);
        Planner::Daily {
            costs,
            day,
            days: DAILY_DAYS,
            budget,
        }
    } else {
        Planner::Rules(costs, budget.as_ref())
    };
    run_gate(
        &mut units,
        seed,
        threads,
        &rerun,
        &Logs::from_env(),
        &planner,
        out,
    )
}

/// Whether the gate resolves a [`Budget`] ([`time_budget`]): with
/// `--time-budget`, and on the daily run when `FLAKE_GATE_BUDGET` (`env`)
/// replaces [`DAILY_BUDGET`]. One budget, resolved once, is what plans the
/// run and what the line that repeats it carries.
pub fn wants_budget(args: &Args, env: Option<&str>) -> bool {
    args.time_budget || (args.daily && env.is_some_and(|v| !v.trim().is_empty()))
}

/// The planned load of the slowest Test shard: the most of the `planned
/// load, shard N: S s` lines `scripts/ci-test-shard.sh` prints for
/// `shards` shards, the partition every Test shard of the commit computes
/// from .config/ci-test-weights.txt.
pub fn slowest_shard_plan(root: &Path, shards: usize) -> Result<f64, String> {
    let plan_file = tempfile::NamedTempFile::new().map_err(|e| format!("a plan file: {e}"))?;
    let o = std::process::Command::new(root.join("scripts").join("ci-test-shard.sh"))
        .current_dir(root)
        .env("SHARD", "1")
        .env("TOTAL_SHARDS", shards.to_string())
        .env("PLAN_FILE", plan_file.path())
        .env_remove("PREBUILD")
        .env_remove("PREBUILT")
        .env_remove("ONLY")
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("scripts/ci-test-shard.sh: {e}"))?;
    if !o.status.success() {
        return Err(format!(
            "scripts/ci-test-shard.sh exited {}: {}",
            o.status,
            String::from_utf8_lossy(&o.stdout).trim()
        ));
    }
    shard_plan_max(&String::from_utf8_lossy(&o.stdout))
        .ok_or_else(|| "scripts/ci-test-shard.sh printed no planned load".to_string())
}

/// The most of the `  planned load, shard N: S s` lines in `text`.
pub fn shard_plan_max(text: &str) -> Option<f64> {
    text.lines()
        .filter_map(|l| {
            let rest = l.trim().strip_prefix("planned load, shard ")?;
            let (_, s) = rest.split_once(": ")?;
            s.strip_suffix(" s")?.trim().parse::<f64>().ok()
        })
        .reduce(f64::max)
}

/// Where the budget comes from, in this order: `FLAKE_GATE_BUDGET`
/// (seconds); the slowest of `FLAKE_GATE_SHARDS` Test shards' planned load
/// less the seconds since `FLAKE_GATE_SETUP_SINCE` (a Unix time: when the CI
/// run's tests were ready, which the Test shards wait for too); else
/// [`BUDGET_FALLBACK`]. `Err` is the exit code of a bad variable.
fn time_budget(root: &Path, out: &mut dyn Write) -> Result<Result<Budget, i32>, Fail> {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    if let Some(v) = var("FLAKE_GATE_BUDGET") {
        return Ok(match v.trim().parse::<f64>() {
            Ok(s) if s.is_finite() && s >= 0.0 => Ok(Budget {
                seconds: s,
                how: "FLAKE_GATE_BUDGET".into(),
            }),
            _ => {
                writeln!(
                    out,
                    "::error::flake gate: FLAKE_GATE_BUDGET must be seconds, a number, not {}",
                    crate::pystr::repr(&v)
                )?;
                Err(2)
            }
        });
    }
    let fallback = |why: String| Budget {
        seconds: BUDGET_FALLBACK,
        how: format!("the fallback BUDGET_FALLBACK: {why}"),
    };
    let Some(shards) = var("FLAKE_GATE_SHARDS") else {
        return Ok(Ok(fallback("FLAKE_GATE_SHARDS is not set".into())));
    };
    let Some(shards) = shards.trim().parse::<usize>().ok().filter(|n| *n > 0) else {
        return Ok(Ok(fallback(format!(
            "FLAKE_GATE_SHARDS is not a shard count: {}",
            crate::pystr::repr(&shards)
        ))));
    };
    let load = match slowest_shard_plan(root, shards) {
        Ok(l) => l,
        Err(e) => return Ok(Ok(fallback(e))),
    };
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let setup = var("FLAKE_GATE_SETUP_SINCE")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map_or(0, |t| now.saturating_sub(t));
    Ok(Ok(Budget {
        seconds: (load - setup as f64).max(0.0),
        how: format!(
            "the slowest of {shards} Test shards plans {load:.0} s (scripts/ci-test-shard.sh's partition of .config/ci-test-weights.txt), less {setup} s of the gate's setup since the CI run's tests were ready"
        ),
    }))
}

/// The machine's online logical CPUs, as Python's `os.cpu_count()` counts
/// them (`sysconf(_SC_NPROCESSORS_ONLN)`, by `getconf`): not reduced by an
/// affinity mask or a container's CPU quota, as
/// `std::thread::available_parallelism` would be. 4 when neither answers.
fn cpu_count() -> usize {
    std::process::Command::new("getconf")
        .arg("_NPROCESSORS_ONLN")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .parse::<usize>()
                .ok()
        })
        .filter(|&n| n > 0)
        .or_else(|| {
            std::thread::available_parallelism()
                .ok()
                .map(std::num::NonZero::get)
        })
        .unwrap_or(4)
}
