//! The plan: how many runs each selected test gets, and on a pull request
//! whether that fits the gate's time budget (the rules are in the
//! [module docs](super)).
//!
//! The estimate is the weights' own: a target's seconds in
//! .config/ci-test-weights.txt are its two CI passes, the time of running it
//! twice, which is what one run of the gate does (its two lanes). A process
//! pair that runs `n` of the target's `listed` tests is charged its start,
//! [`START_SECONDS`] (or the whole weight, when less), in full and
//! [`PARALLEL_SHARE`] times `n / listed` of the rest, at most all of it,
//! plus `@per_target`; so a whole target costs its weight, as in the shard
//! partition. A target or unit test binary with no
//! weight is charged the file's `@default` (10 s), the weight the shard
//! partition gives a target it does not list.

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

/// What starting one unit's two processes costs a run whatever share of its
/// tests they run, seconds: the bundle binary's start and the test
/// fixture's (with [`PARALLEL_SHARE`], fitted on B575am's pull request).
pub const START_SECONDS: f64 = 1.2;

/// How much more of a target's weight a few of its tests cost than their
/// share: the weight is the target's wall time with its tests four at a time
/// (`--test-threads` on CI's four core runners), and a test run alone, or
/// with a few, has none to overlap with. Fitted with [`START_SECONDS`] on
/// B575am's pull request: run 50869662180 took 36 s a run where this
/// plans 35.7 s, and run 50863026609 30 to 35 s where it plans 41.8 s.
pub const PARALLEL_SHARE: f64 = 3.0;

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

/// How the gate plans its runs.
#[derive(Clone, Debug)]
pub enum Planner<'a> {
    /// Today's rules, fitted to the budget when there is one
    /// ([`plan_runs`]).
    Rules(Costs, Option<&'a Budget>),
    /// The daily run: today's slice of the full selection ([`plan_daily`]).
    Daily {
        /// The weights file's costs.
        costs: Costs,
        /// The day number, the seed that picks the slice.
        day: u64,
        /// The fewest slices, so days of a full pass.
        days: usize,
        /// A day's test time, seconds.
        budget: f64,
    },
}

/// One selected test: its unit's index and its name.
type Test = (usize, String);

/// The planned runs of every test, kept as how many tests of each unit run
/// in each run, so the cost of adding one is a sum over its runs.
struct Tally<'a> {
    units: &'a [Unit],
    costs: Costs,
    /// `counts[u][k]`: the selected tests of unit `u` that run in run `k + 1`,
    /// for the units with any: a tally of one item (the daily run costs
    /// thousands one at a time) is as cheap as the item.
    counts: BTreeMap<usize, [usize; RUNS]>,
    runs: BTreeMap<Test, usize>,
    total: f64,
}

impl<'a> Tally<'a> {
    fn new(units: &'a [Unit], costs: Costs) -> Self {
        Tally {
            units,
            costs,
            counts: BTreeMap::new(),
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
        let start = START_SECONDS.min(w);
        let share = (PARALLEL_SHARE * running as f64 / listed as f64).min(1.0);
        self.costs.per_target + start + (w - start) * share
    }

    /// What giving `t` `runs` runs adds (more than it has now).
    fn added_cost(&self, t: &Test, runs: usize) -> f64 {
        let have = self.runs.get(t).copied().unwrap_or(0);
        let counts = self.counts.get(&t.0).copied().unwrap_or([0; RUNS]);
        (have..runs.min(RUNS))
            .map(|k| {
                let n = counts[k];
                self.run_cost(t.0, n + 1) - self.run_cost(t.0, n)
            })
            .sum()
    }

    fn set(&mut self, t: &Test, runs: usize) {
        let add = self.added_cost(t, runs);
        let have = self.runs.get(t).copied().unwrap_or(0);
        let counts = self.counts.entry(t.0).or_insert([0; RUNS]);
        for c in counts.iter_mut().take(runs.min(RUNS)).skip(have) {
            *c += 1;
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
        "not run on this pull request ({}; the daily run on main runs those of them the full selection holds, a slice a day):",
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

/// The daily run's plan, for the tests that check it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DailyPlan {
    /// The full selection's estimate with every test at [`RUNS`], seconds.
    pub estimate: f64,
    /// How many slices, so how many days a full pass takes.
    pub days: usize,
    /// Today's slice, `day % days`.
    pub slice: usize,
    /// Each slice's planned test time, seconds.
    pub slice_seconds: Vec<f64>,
    /// Today's tests, `(unit label, test)`, each at [`RUNS`].
    pub tests: Vec<(String, String)>,
}

/// The days since 1970-01-01 of a `YYYY-MM-DD` date (the proleptic
/// Gregorian calendar), or `None` when it is not one.
pub fn day_number(date: &str) -> Option<u64> {
    let mut it = date.trim().splitn(3, '-');
    let y: i64 = it.next()?.parse().ok()?;
    let m: i64 = it.next()?.parse().ok()?;
    let d: i64 = it.next()?.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) || y < 1970 {
        return None;
    }
    // Howard Hinnant's days_from_civil.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    u64::try_from(era * 146_097 + doe - 719_468).ok()
}

/// The `YYYY-MM-DD` of a day number, as [`day_number`] counts.
pub fn date_of(day: u64) -> String {
    // Howard Hinnant's civil_from_days.
    let z = day as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

/// The daily run's plan: the full selection, every test at [`RUNS`], cut
/// into `days` slices (at least `min_days`, more only when a slice would
/// pass `budget`), and today's slice, `day % days`, written to the units'
/// `runs` (every other test 0); prints it.
///
/// A slice is a run of consecutive items in a fixed order (unit label, then
/// test name), each item a whole unit when its target runs whole beside its
/// selected tests (its neighbours run every run anyway), else one test.
/// `days` is the fewest such slices that each fit `budget` (filled in order,
/// a new slice when the next item would pass it), at least `min_days`; the
/// slices are then made as even as that count allows (the least cap that
/// still needs no more slices, the costliest halved up to `days`), so the
/// count grows only when the suite no longer fits, not with where cuts
/// happen to fall. Over `days` consecutive days every test runs
/// [`RUNS`] times once; the day number (days since 1970-01-01, UTC) is the
/// seed that picks the slice and is printed, so any day's slice repeats.
pub fn plan_daily(
    units: &mut [Unit],
    day: u64,
    min_days: usize,
    budget: f64,
    costs: &Costs,
    out: &mut dyn Write,
) -> std::io::Result<DailyPlan> {
    let (plan, today) = make_daily(units, day, min_days, budget, *costs);
    for u in units.iter_mut() {
        u.runs.clear();
    }
    for (ui, name) in &today {
        units[*ui].runs.insert(name.clone(), RUNS);
    }
    writeln!(
        out,
        "flake gate: daily run of {} (day seed {day}): the full selection, {} tests at {RUNS} runs each, is estimated at {:.0} s; cut into {} slices of at most {budget:.0} s, so a full pass takes {} days",
        date_of(day),
        units.iter().map(|u| u.selected.len()).sum::<usize>(),
        plan.estimate,
        plan.days,
        plan.days
    )?;
    for (i, s) in plan.slice_seconds.iter().enumerate() {
        let mark = if i == plan.slice { "  <- today" } else { "" };
        writeln!(out, "  slice {}/{}: {s:.0} s{mark}", i + 1, plan.days)?;
    }
    if plan.days > min_days {
        writeln!(
            out,
            "::warning::flake gate: the full selection no longer fits {min_days} days of {budget:.0} s; a full pass takes {} days",
            plan.days
        )?;
    }
    let today_s = plan.slice_seconds.get(plan.slice).copied().unwrap_or(0.0);
    if today_s > budget + 1e-6 {
        writeln!(
            out,
            "::warning::flake gate: today's slice is estimated at {today_s:.0} s, over the {budget:.0} s budget: one item of it is larger than a day's budget"
        )?;
    }
    writeln!(
        out,
        "flake gate: today's slice {} of {} (day seed {day} mod {}), {} test(s) at {RUNS} runs, estimated {today_s:.0} s of the {budget:.0} s budget:",
        plan.slice + 1,
        plan.days,
        plan.days,
        plan.tests.len()
    )?;
    for (lab, n) in &plan.tests {
        writeln!(out, "  {lab}: {n}")?;
    }
    Ok(plan)
}

fn make_daily(
    units: &[Unit],
    day: u64,
    min_days: usize,
    budget: f64,
    costs: Costs,
) -> (DailyPlan, Vec<Test>) {
    // The items, in a fixed order.
    let mut order: Vec<usize> = (0..units.len()).collect();
    order.sort_by(|a, b| units[*a].label.cmp(&units[*b].label));
    let mut items: Vec<Vec<Test>> = Vec::new();
    for ui in order {
        let u = &units[ui];
        let mut names = u.selected.clone();
        names.sort();
        if u.neighbours.is_empty() {
            items.extend(names.into_iter().map(|n| vec![(ui, n)]));
        } else {
            items.push(names.into_iter().map(|n| (ui, n)).collect());
        }
    }
    let cost_of = |tests: &[Test]| {
        let mut t = Tally::new(units, costs);
        for x in tests {
            t.set(x, RUNS);
        }
        t.total
    };
    let costs_each: Vec<f64> = items.iter().map(|i| cost_of(i)).collect();
    let all: Vec<Test> = items.iter().flatten().cloned().collect();
    let estimate = cost_of(&all);
    // The items in order, a new slice whenever the next would take this one
    // past `cap`: the fewest slices of at most `cap` there can be (an item
    // past it alone in its own). A whole-unit item is the only one of its
    // unit, so what it adds is its own cost; a one-test item adds what its
    // runs add to the tests of its unit already in the slice.
    let fill = |cap: f64| -> Vec<Vec<usize>> {
        let mut parts: Vec<Vec<usize>> = Vec::new();
        let mut part: Vec<usize> = Vec::new();
        let mut tally = Tally::new(units, costs);
        for (i, item) in items.iter().enumerate() {
            let add = match item.as_slice() {
                [t] => tally.added_cost(t, RUNS),
                _ => costs_each[i],
            };
            if !part.is_empty() && tally.total + add > cap + 1e-6 {
                parts.push(std::mem::take(&mut part));
                tally = Tally::new(units, costs);
            }
            for t in item {
                tally.set(t, RUNS);
            }
            part.push(i);
        }
        if !part.is_empty() {
            parts.push(part);
        }
        parts
    };
    let most = items.len().max(1);
    let days = fill(budget).len().max(min_days).max(1).min(most);
    // As even as `days` slices allow: the least cap that `fill` keeps to
    // `days` slices (bisected; a cap of every item's cost together is one
    // slice), then the costliest slices halved until there are `days`.
    let (mut lo, mut hi) = (0.0_f64, costs_each.iter().sum::<f64>().max(budget));
    for _ in 0..64 {
        let mid = (lo + hi) / 2.0;
        if fill(mid).len() <= days {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let mut parts = fill(hi);
    let part_cost = |p: &[usize]| {
        let tests: Vec<Test> = p.iter().flat_map(|&i| items[i].iter().cloned()).collect();
        cost_of(&tests)
    };
    while parts.len() < days {
        let Some(at) = (0..parts.len())
            .filter(|&k| parts[k].len() > 1)
            .max_by(|&a, &b| part_cost(&parts[a]).total_cmp(&part_cost(&parts[b])))
        else {
            break;
        };
        let half = parts[at].iter().map(|&i| costs_each[i]).sum::<f64>() / 2.0;
        let mut cum = 0.0;
        let cut = parts[at]
            .iter()
            .position(|&i| {
                cum += costs_each[i];
                cum >= half
            })
            .map_or(1, |k| (k + 1).min(parts[at].len() - 1));
        let tail = parts[at].split_off(cut);
        parts.insert(at + 1, tail);
    }
    let days = parts.len().max(1);
    let slices: Vec<Vec<Test>> = parts
        .iter()
        .map(|p| p.iter().flat_map(|&i| items[i].iter().cloned()).collect())
        .collect();
    let seconds: Vec<f64> = slices.iter().map(|s| cost_of(s)).collect();
    let slice = (day % days as u64) as usize;
    let today = slices.get(slice).cloned().unwrap_or_default();
    let plan = DailyPlan {
        estimate,
        days,
        slice,
        slice_seconds: seconds,
        tests: today
            .iter()
            .map(|t| (units[t.0].label.clone(), t.1.clone()))
            .collect(),
    };
    (plan, today)
}
