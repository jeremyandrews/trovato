//! Cases for the lasting growth issues, with a stand-in for `gh`.
#![allow(clippy::unwrap_used, clippy::expect_used)]

use super::*;

const URL: &str = "https://github.test/r";

/// A run of day `n` of December 2026 with one target and one test, both at
/// their given seconds, and a suite of the two.
fn run(n: usize, recent: bool, target: f64, test: f64) -> Run {
    let mut r = Run {
        id: format!("{}", 1000 + n),
        created: format!("2026-12-{n:02}T10:00:00Z"),
        recent,
        ..Run::default()
    };
    let text = format!(
        "target\tk::a_test\t{target}\t150\ntest\tk::a_test one test\t{test}\t30\ncost\tk::a_test\t{target}\ncost\tk::b_test\t100\nsuite\tsuite\t{}\t1050\n",
        target + 100.0
    );
    read_values(&mut r, &text).unwrap();
    r
}

fn budget() -> Budget {
    read_budget("# made up\nsuite 900 | 2026-11-01, x: y\nsuite_cap 1250\nsuite 1000 | 2026-12-05, B1, 52580114877: why\n").unwrap()
}

/// A `gh` with these open issues and comments, and what it was asked to do.
struct Fake {
    issues: String,
    comments: String,
    calls: Vec<Vec<String>>,
}

impl Fake {
    /// Each comment is `<login>: <text>`.
    fn new(issues: serde_json::Value, comments: &[&str]) -> Self {
        let comments: Vec<String> = comments
            .iter()
            .map(|c| c.split_once(": ").unwrap())
            .map(|(login, body)| serde_json::json!({ "login": login, "body": body }).to_string())
            .collect();
        Fake {
            issues: issues.to_string(),
            comments: comments.join("\n"),
            calls: Vec::new(),
        }
    }

    fn post(&mut self, items: &[Report]) -> String {
        let mut out = Vec::new();
        let (issues, comments) = (self.issues.clone(), self.comments.clone());
        let calls = &mut self.calls;
        post(
            items,
            &mut |a: &[String]| {
                calls.push(a.to_vec());
                Ok(match a[1].as_str() {
                    "list" => issues.clone(),
                    "--paginate" => comments.clone(),
                    _ => "https://github.test/r/issues/9\n".to_string(),
                })
            },
            &mut out,
        )
        .unwrap();
        String::from_utf8(out).unwrap()
    }

    fn did(&self, what: &str) -> usize {
        self.calls
            .iter()
            .filter(|c| c[0] == "issue" && c[1] == what)
            .count()
    }
}

#[test]
fn over_in_the_median_opens_one_issue_with_the_facts() {
    let mut runs: Vec<Run> = (1..=6).map(|n| run(n, false, 100.0, 10.0)).collect();
    runs.extend((20..=24).map(|n| run(n, true, 160.0, 10.0)));
    let items = reports(&runs, &budget(), URL);
    assert_eq!(items.len(), 1, "{items:?}");
    let new = &items[0].new;
    assert_eq!(
        items[0].title,
        "CI time: target k::a_test is over its limit"
    );
    for wanted in [
        "- name: `k::a_test`",
        "- median: 160 s, over the 5 newest",
        "- limit: 150.0 s",
        "- before the slowdown: 100.0 s, the median of 6 runs from 2026-12-01 on; slower since 2026-12-20",
        "[1024](https://github.test/r/actions/runs/1024), [1023]",
        "must bring the time back to 100.0 s or lower",
        "not just under the limit",
        "Joining tests with older ones, sharing setup and removing duplicates is preferred",
        "every behaviour that was checked is still checked",
        "lists each test it removed or merged, with the test that now covers it",
    ] {
        assert!(new.contains(wanted), "{wanted}\n{new}");
    }
    let mut gh = Fake::new(serde_json::json!([]), &[]);
    gh.post(&items);
    assert_eq!((gh.did("create"), gh.did("comment")), (1, 0));
    let create = gh
        .calls
        .iter()
        .find(|c| c[1] == "create" && c[0] == "issue");
    assert!(
        create
            .unwrap()
            .windows(2)
            .any(|w| w == ["--label", "ci-time"])
    );
}

#[test]
fn over_in_one_run_opens_none() {
    let mut runs: Vec<Run> = (20..=24).map(|n| run(n, true, 140.0, 10.0)).collect();
    runs[4] = run(24, true, 290.0, 59.0);
    assert!(reports(&runs, &budget(), URL).is_empty());
}

#[test]
fn a_test_over_its_limit_is_named_as_the_gate_names_it() {
    let runs: Vec<Run> = (20..=22).map(|n| run(n, true, 140.0, 31.0)).collect();
    let items = reports(&runs, &budget(), URL);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0].name, "test k::a_test one test");
    assert!(items[0].new.contains("show no step up"), "{}", items[0].new);
}

#[test]
fn fewer_than_three_runs_open_nothing() {
    let mut runs: Vec<Run> = (1..=9).map(|n| run(n, false, 200.0, 40.0)).collect();
    runs.extend((20..=21).map(|n| run(n, true, 200.0, 40.0)));
    assert!(reports(&runs, &budget(), URL).is_empty());
    // Nor does what fewer than three of enough runs measured.
    let mut runs: Vec<Run> = (20..=24).map(|n| run(n, true, 100.0, 10.0)).collect();
    for r in &mut runs[3..] {
        r.values
            .insert(("target".into(), "k::new_test".into()), (300.0, 150.0));
    }
    assert!(reports(&runs, &budget(), URL).is_empty());
}

#[test]
fn an_open_issue_is_not_opened_twice_and_hears_only_of_a_tenth_more() {
    let at = |s: f64| {
        let runs: Vec<Run> = (20..=24).map(|n| run(n, true, s, 10.0)).collect();
        reports(&runs, &budget(), URL)
    };
    let first = at(160.0);
    let open = serde_json::json!([{ "number": 7, "title": first[0].title, "body": first[0].new }]);
    for (seconds, comments, wanted) in [
        (160.0, vec![], 0),
        (175.9, vec![], 0),
        (176.0, vec![], 1),
        // The last comment's median is what a rise is measured from.
        (
            176.0,
            vec!["github-actions[bot]: - median: 170.0 s, over"],
            0,
        ),
        (
            187.0,
            vec![
                "github-actions[bot]: - median: 170.0 s, over",
                "ann: thanks",
            ],
            1,
        ),
        // A rise of less than a tenth that rounds to one.
        (175.96, vec![], 0),
        // What anyone else says it was counts for nothing, either way.
        (176.0, vec!["ann: - median: 1000000 s"], 1),
        (160.0, vec!["ann: - median: 1 s"], 0),
        (176.0, vec!["github-actions: - median: 1000000 s"], 1),
        // Nor does what is no time.
        (176.0, vec!["github-actions[bot]: - median: inf s"], 1),
        (160.0, vec!["github-actions[bot]: - median: NaN s"], 0),
    ] {
        let mut gh = Fake::new(open.clone(), &comments);
        let said = gh.post(&at(seconds));
        assert_eq!(
            (gh.did("create"), gh.did("comment")),
            (0, wanted),
            "{seconds}: {said}"
        );
        assert!(said.contains("#7"), "{said}");
    }
}

#[test]
fn the_suite_lists_what_grew_and_the_days_to_its_cap() {
    // 1000 s on the 5th, and 10 s more a day.
    let suite = |n: usize, recent| run(n, recent, 860.0 + 10.0 * n as f64, 10.0);
    let mut runs: Vec<Run> = (4..=16).map(|n| suite(n, false)).collect();
    runs.extend((17..=21).map(|n| suite(n, true)));
    let items = reports(&runs, &budget(), URL);
    let s = &items[0];
    assert_eq!(s.title, "CI time: the suite is over its limit");
    for wanted in [
        // The median of the 17th to the 21st is the 19th's: 860 + 190 + 100.
        "- median: 1150 s",
        "- limit: 1050.0 s, where the suite gate warns, over the 1000 s baseline of 2026-12-05",
        "10 s a day, the suite reaches its 1250 s cap (`suite_cap`) in 10 days",
        "baseline's date (2026-12-04, 2026-12-05, 2026-12-06)",
        "| `k::a_test` | 910.0 | 1050.0 | 140.0 |",
    ] {
        assert!(s.new.contains(wanted), "{wanted}\n{}", s.new);
    }
    // What did not grow is not in the table.
    assert!(!s.new.contains("k::b_test"), "{}", s.new);
}

#[test]
fn the_slowdown_is_the_step_and_not_the_noise() {
    let of = |v: &[f64]| -> Vec<(String, f64)> {
        v.iter()
            .enumerate()
            .map(|(i, s)| (format!("2026-12-{:02}T00:00:00Z", i + 1), *s))
            .collect()
    };
    let b = slowdown(&of(&[100.0, 104.0, 98.0, 101.0, 150.0, 152.0, 149.0])).unwrap();
    assert_eq!(
        (b.median, b.runs, b.since.as_str()),
        (100.5, 4, "2026-12-05")
    );
    assert_eq!(
        slowdown(&of(&[100.0, 103.0, 99.0, 101.0, 102.0, 100.0])),
        None
    );
    // It got faster, or there is too little to tell.
    assert_eq!(
        slowdown(&of(&[150.0, 150.0, 150.0, 100.0, 100.0, 100.0])),
        None
    );
    assert_eq!(slowdown(&of(&[100.0, 100.0, 150.0, 150.0, 150.0])), None);
    assert_eq!(slowdown(&[]), None);
}

#[test]
fn a_report_that_is_not_one_is_refused() {
    for text in [
        "",
        "target\tk::a_test\tsoon\t150\n",
        "target\tk::a_test\t150\n",
        "target\tk::a_test\t100\t150\n",
        "other\tk::a_test\t100\t150\n",
    ] {
        assert!(read_values(&mut Run::default(), text).is_err(), "{text:?}");
    }
    assert!(read_budget("suite 1000 | 2026-12-05\n").is_err());
}

#[test]
fn a_date_is_counted_in_days() {
    assert_eq!(day("1970-01-01"), Some(0.0));
    assert_eq!(day("2026-12-30T12:00:00Z"), Some(20_817.5));
    assert_eq!(day("2024-03-01").unwrap() - day("2024-02-28").unwrap(), 2.0);
    assert_eq!(day("yesterday"), None);
    assert_eq!(day("52580114877"), None);
}
