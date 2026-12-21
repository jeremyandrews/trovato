//! The plan: how many runs each selected test gets, and on a pull request
//! whether that fits the gate's time budget (the rules are in the
//! [module docs](super)).
//!
//! The estimate is the weights' own: a target's seconds in
//! .config/ci-test-weights.txt are its two CI passes, the time of running it
//! twice, which is what one run of the gate does (its two lanes). A process
//! that runs `n` of the target's `listed` tests is charged `n / listed` of
//! the weight, plus `@per_target` for starting it; a target or unit test
//! binary with no weight is charged the file's `@default` (10 s), the weight
//! the shard partition gives a target it does not list.

use std::collections::BTreeMap;
use std::io::Write;
use std::path::Path;

use super::lex::read_text;
use super::pyrandom::PyRandom;
use super::run::Unit;
use super::{REDUCED_RUNS, RUNS, SAMPLE_CAP};
use crate::pystr::splitlines;

/// What a target the weights file does not list costs when the file has no
/// `@default` line: the line's value when this was written.
pub const DEFAULT_WEIGHT: f64 = 10.0;

/// The file's `@default` and `@per_target`, in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Costs {
    /// A target with no weight of its own (`@default`).
    pub default_weight: f64,
    /// Starting a target's process, on top of its tests (`@per_target`).
    pub per_target: f64,
}

impl Default for Costs {
    fn default() -> Self {
        Costs {
            default_weight: DEFAULT_WEIGHT,
            per_target: 0.0,
        }
    }
}

/// `@default` and `@per_target` from `.config/ci-test-weights.txt`.
pub fn load_costs(root: &Path) -> Costs {
    let mut c = Costs::default();
    let Ok(text) = read_text(&root.join(".config").join("ci-test-weights.txt")) else {
        return c;
    };
    for line in splitlines(&text) {
        let line = line.split('#').next().unwrap_or("");
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() < 2 {
            continue;
        }
        let Ok(v) = parts[1].parse::<f64>() else {
            continue;
        };
        match parts[0] {
            "@default" => c.default_weight = v,
            "@per_target" => c.per_target = v,
            _ => {}
        }
    }
    c
}

/// The gate's time budget for its test time, and how it was set.
#[derive(Clone, Debug, PartialEq)]
pub struct Budget {
    /// Seconds, in the weights' measure.
    pub seconds: f64,
    /// Where the number came from, printed with it.
    pub how: String,
}

/// One selected test: its unit's index and its name.
type Test = (usize, String);

/// The planned runs of every test, kept as how many tests of each unit run
/// in each run, so the cost of adding one is a sum over its runs.
struct Tally<'a> {
    units: &'a [Unit],
    costs: Costs,
    /// `counts[u][k]`: the selected tests of unit `u` that run in run `k + 1`.
    counts: Vec<[usize; RUNS]>,
    runs: BTreeMap<Test, usize>,
    total: f64,
}

impl<'a> Tally<'a> {
    fn new(units: &'a [Unit], costs: Costs) -> Self {
        Tally {
            units,
            costs,
            counts: vec![[0; RUNS]; units.len()],
            runs: BTreeMap::new(),
            total: 0.0,
        }
    }

    /// One process pair of unit `u` running `n` of its selected tests.
    fn run_cost(&self, u: usize, n: usize) -> f64 {
        if n == 0 {
            return 0.0;
        }
        let unit = &self.units[u];
        let w = unit.weight.unwrap_or(self.costs.default_weight);
        let running = n + unit.neighbours.len();
        let listed = unit.listed.max(running).max(1);
        self.costs.per_target + w * running as f64 / listed as f64
    }

    /// What giving `t` `runs` runs adds (more than it has now).
    fn added_cost(&self, t: &Test, runs: usize) -> f64 {
        let have = self.runs.get(t).copied().unwrap_or(0);
        (have..runs.min(RUNS))
            .map(|k| {
                let n = self.counts[t.0][k];
                self.run_cost(t.0, n + 1) - self.run_cost(t.0, n)
            })
            .sum()
    }

    fn set(&mut self, t: &Test, runs: usize) {
        let add = self.added_cost(t, runs);
        let have = self.runs.get(t).copied().unwrap_or(0);
        for k in have..runs.min(RUNS) {
            self.counts[t.0][k] += 1;
        }
        self.total += add;
        self.runs.insert(t.clone(), runs.min(RUNS).max(have));
    }

    /// Gives `t` `runs` runs when the total stays within `budget`.
    fn fit(&mut self, t: &Test, runs: usize, budget: f64) -> bool {
        // A rounding error of the sum must not refuse what exactly fits.
        if self.total + self.added_cost(t, runs) <= budget + 1e-6 {
            self.set(t, runs);
            true
        } else {
            false
        }
    }
}

/// The plan that was made, for the tests that check it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    /// Today's rules' estimate of the whole selection, seconds.
    pub estimate: f64,
    /// The planned test time, seconds.
    pub planned: f64,
    /// Whether the budget cut the selection (false: today's rules).
    pub budgeted: bool,
    /// The runs of the added or changed tests, when budgeted.
    pub direct_runs: usize,
    /// Each group, `(unit label, test)`, in plan order: (a) the added or
    /// changed tests, (b) the sample at [`RUNS`], (c) the rest that fit at
    /// [`REDUCED_RUNS`], and those left out.
    pub direct: Vec<(String, String)>,
    /// Group (b).
    pub sample: Vec<(String, String)>,
    /// Group (c).
    pub reduced: Vec<(String, String)>,
    /// Not run.
    pub left: Vec<(String, String)>,
}

/// Every selected test, in the units' order.
fn every_test(units: &[Unit]) -> Vec<Test> {
    units
        .iter()
        .enumerate()
        .flat_map(|(i, u)| u.selected.iter().map(move |n| (i, n.clone())))
        .collect()
}

/// Today's rules: every test [`RUNS`] times, or past [`SAMPLE_CAP`] a seeded
/// sample of that many [`RUNS`] times and the rest [`REDUCED_RUNS`].
fn todays_rules<'a>(units: &'a [Unit], costs: Costs, seed: u64) -> (Tally<'a>, Option<Vec<Test>>) {
    let every = every_test(units);
    let mut tally = Tally::new(units, costs);
    if every.len() > SAMPLE_CAP {
        let sample = PyRandom::new(seed).sample(&every, SAMPLE_CAP);
        for t in &every {
            tally.set(t, REDUCED_RUNS);
        }
        for t in &sample {
            tally.set(t, RUNS);
        }
        (tally, Some(sample))
    } else {
        for t in &every {
            tally.set(t, RUNS);
        }
        (tally, None)
    }
}

/// Decides how many runs each selected test gets and writes it to the
/// units' `runs`, printing the plan; returns it, with a summary line for the
/// gate's last line.
///
/// With no budget, or one the selection at today's rules fits, today's
/// rules. Otherwise, in this order and never past the budget: (a) every test
/// the change adds or changes, [`RUNS`] times if they all fit, else as many
/// times as fit and at least once; (b) of the tests selected only through a
/// changed helper or fixture, in an order drawn from `seed`, up to
/// [`SAMPLE_CAP`] that fit at [`RUNS`]; (c) the rest of them, in that order,
/// each that fits at [`REDUCED_RUNS`]; anything left does not run. The
/// only plan past the budget is one run of the tests of (a), when even that
/// does not fit: those always run.
pub fn plan_runs(
    units: &mut [Unit],
    seed: u64,
    costs: &Costs,
    budget: Option<&Budget>,
    out: &mut dyn Write,
) -> std::io::Result<(Plan, String)> {
    let (plan, runs) = make_plan(units, seed, *costs, budget);
    for u in units.iter_mut() {
        u.runs.clear();
    }
    for ((ui, name), r) in runs {
        units[ui].runs.insert(name, r);
    }
    let summary = print_plan(&plan, seed, budget, out)?;
    Ok((plan, summary))
}

fn make_plan(
    units: &[Unit],
    seed: u64,
    costs: Costs,
    budget: Option<&Budget>,
) -> (Plan, BTreeMap<Test, usize>) {
    let label = |t: &Test| (units[t.0].label.clone(), t.1.clone());
    let (today, sample) = todays_rules(units, costs, seed);
    let estimate = today.total;
    let fits = budget.is_none_or(|b| estimate <= b.seconds + 1e-6);
    if fits {
        let mut plan = Plan {
            estimate,
            planned: estimate,
            ..Plan::default()
        };
        if let Some(sample) = sample {
            let mut s: Vec<(String, String)> = sample.iter().map(label).collect();
            s.sort();
            let mut rest: Vec<(String, String)> = every_test(units)
                .iter()
                .filter(|t| today.runs.get(*t) == Some(&REDUCED_RUNS))
                .map(label)
                .collect();
            rest.sort();
            plan.sample = s;
            plan.reduced = rest;
        }
        return (plan, today.runs);
    }
    let b = budget.map_or(f64::INFINITY, |b| b.seconds);
    let every = every_test(units);
    let (direct, indirect): (Vec<Test>, Vec<Test>) = every
        .into_iter()
        .partition(|t| units[t.0].direct.contains(&t.1));

    // (a) The added or changed tests: the most runs that fit, at least one.
    let mut direct_runs = 1;
    for r in (1..=RUNS).rev() {
        let mut probe = Tally::new(units, costs);
        for t in &direct {
            probe.set(t, r);
        }
        if probe.total <= b + 1e-6 {
            direct_runs = r;
            break;
        }
    }
    let mut tally = Tally::new(units, costs);
    for t in &direct {
        tally.set(t, direct_runs);
    }
    // (b) and (c): the rest in an order drawn from the seed.
    let order = PyRandom::new(seed).sample(&indirect, indirect.len());
    let mut sample = Vec::new();
    let mut after = Vec::new();
    for t in order {
        if sample.len() < SAMPLE_CAP && tally.fit(&t, RUNS, b) {
            sample.push(t);
        } else {
            after.push(t);
        }
    }
    let mut reduced = Vec::new();
    let mut left = Vec::new();
    for t in after {
        if tally.fit(&t, REDUCED_RUNS, b) {
            reduced.push(t);
        } else {
            left.push(t);
        }
    }
    let plan = Plan {
        estimate,
        planned: tally.total,
        budgeted: true,
        direct_runs,
        direct: direct.iter().map(label).collect(),
        sample: sample.iter().map(label).collect(),
        reduced: reduced.iter().map(label).collect(),
        left: left.iter().map(label).collect(),
    };
    (plan, tally.runs)
}

fn print_plan(
    plan: &Plan,
    seed: u64,
    budget: Option<&Budget>,
    out: &mut dyn Write,
) -> std::io::Result<String> {
    let list = |out: &mut dyn Write, tests: &[(String, String)]| -> std::io::Result<()> {
        for (lab, n) in tests {
            writeln!(out, "  {lab}: {n}")?;
        }
        Ok(())
    };
    let est = format!("{:.0} s", plan.estimate);
    match budget {
        Some(b) => writeln!(
            out,
            "flake gate: time budget {:.0} s ({})",
            b.seconds, b.how
        )?,
        None => writeln!(
            out,
            "flake gate: no time budget (a pull request has one; a dispatched or daily run has none unless it sets one)"
        )?,
    }
    if !plan.budgeted {
        let fit = if budget.is_some() {
            ", within the budget"
        } else {
            ""
        };
        let total = plan.sample.len() + plan.reduced.len();
        if plan.sample.is_empty() {
            writeln!(
                out,
                "flake gate: estimated test time {est} (base seed {seed}){fit}: every selected test runs {RUNS} times."
            )?;
            return Ok(format!("every selected test {RUNS} of {RUNS} runs"));
        }
        writeln!(
            out,
            "flake gate: estimated test time {est} (base seed {seed}){fit}: {total} selected tests are more than {SAMPLE_CAP}: a sample of {SAMPLE_CAP} runs {RUNS} times, the rest {REDUCED_RUNS} times."
        )?;
        writeln!(out, "the sample:")?;
        list(out, &plan.sample)?;
        writeln!(out, "the rest ({REDUCED_RUNS} runs):")?;
        list(out, &plan.reduced)?;
        return Ok(format!(
            "the sample {RUNS} of {RUNS} runs, the rest {REDUCED_RUNS} of {REDUCED_RUNS}"
        ));
    }
    let b = budget.map_or(0.0, |b| b.seconds);
    writeln!(
        out,
        "flake gate: estimated test time {est} at today's rules is over the {b:.0} s budget; the plan, in order (base seed {seed}):"
    )?;
    writeln!(
        out,
        "(a) the {} test(s) the change adds or changes, {} run(s) each:",
        plan.direct.len(),
        plan.direct_runs
    )?;
    list(out, &plan.direct)?;
    writeln!(
        out,
        "(b) a seeded sample of {} test(s) selected through a changed helper or fixture, {RUNS} runs each:",
        plan.sample.len()
    )?;
    list(out, &plan.sample)?;
    writeln!(
        out,
        "(c) {} more of them, {REDUCED_RUNS} runs each:",
        plan.reduced.len()
    )?;
    list(out, &plan.reduced)?;
    writeln!(
        out,
        "not run on this pull request ({}; the daily full run on main runs them):",
        plan.left.len()
    )?;
    list(out, &plan.left)?;
    if plan.planned > b + 1e-6 {
        writeln!(
            out,
            "::warning::flake gate: one run of the tests the change adds or changes is estimated at {:.0} s, over the {b:.0} s budget; they run once regardless",
            plan.planned
        )?;
    }
    writeln!(
        out,
        "flake gate: planned test time {:.0} s of the {b:.0} s budget",
        plan.planned
    )?;
    Ok(format!(
        "budgeted: {} added or changed {} of {} runs, {} sampled {RUNS} of {RUNS}, {} more {REDUCED_RUNS} of {REDUCED_RUNS}, {} left to the daily run",
        plan.direct.len(),
        plan.direct_runs,
        plan.direct_runs,
        plan.sample.len(),
        plan.reduced.len(),
        plan.left.len()
    ))
}
