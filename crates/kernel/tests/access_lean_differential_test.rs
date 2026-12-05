#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The Rust access rule against its Lean model (B400a).
//!
//! `verification/` holds a Lean model of [`decide_item_access`] and proofs of
//! what it guarantees. Those proofs are about the code that ships only if the
//! two give the same answer, and this test is where that is checked: it starts
//! the model's oracle, `trovato_spec`, once, streams generated facts to it one
//! JSON line at a time, and compares each answer with the Rust function's. It
//! also replays the hand written cases of `tests/fixtures/access_cases.json`
//! and checks the oracle's schema against `verification/schema.txt`.
//!
//! Skipped (each test returns at once, passing) unless `TROVATO_SPEC_BIN`
//! names the oracle, so `cargo test` without Lean still passes. CI's Lean job
//! always sets it:
//!
//! ```sh
//! cd verification && lake build
//! TROVATO_SPEC_BIN=$PWD/.lake/build/bin/trovato_spec PROPTEST_CASES=20000 \
//!   cargo test -p trovato-kernel --test access_lean_differential_test -- --nocapture
//! ```
//!
//! A mismatch prints the facts as JSON: feed that line to `trovato_spec` and
//! to the Rust function to see which is wrong, then change the Rust or the
//! model (and its proofs). See `verification/README.md`.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use proptest::prelude::*;
use proptest::test_runner::{Config, TestCaseError, TestRunner};
use serde::Deserialize;
use trovato_kernel::access::{
    AccessDecision, AccessFacts, AccessStep, GroupAccessFacts, GroupRoleFacts, GroupStanding,
    GroupTypeFacts, ItemFacts, Membership, PluginVerdict, StageFacts, StageVisibilityFact,
    Standing, ViewerFacts, decide_item_access,
};
use trovato_kernel::group::RoleScope;
use uuid::Uuid;

/// The oracle, started once per test.
struct Oracle {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Oracle {
    /// `None` when `TROVATO_SPEC_BIN` is not set.
    fn start() -> Option<Self> {
        let Ok(bin) = std::env::var("TROVATO_SPEC_BIN") else {
            eprintln!("skipped: TROVATO_SPEC_BIN is not set (see verification/README.md)");
            return None;
        };
        let mut child = Command::new(&bin)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("start the Lean oracle {bin}: {e}"));
        let stdin = child.stdin.take().expect("stdin");
        let stdout = BufReader::new(child.stdout.take().expect("stdout"));
        Some(Self {
            child,
            stdin,
            stdout,
        })
    }

    /// The model's answer for `facts`, as the JSON it wrote.
    fn ask(&mut self, facts: &AccessFacts) -> serde_json::Value {
        let line = serde_json::to_string(facts).expect("facts serialize");
        writeln!(self.stdin, "{line}").expect("write to the oracle");
        self.stdin.flush().expect("flush to the oracle");
        let mut answer = String::new();
        self.stdout
            .read_line(&mut answer)
            .expect("read from the oracle");
        assert!(!answer.is_empty(), "the oracle closed its output on {line}");
        serde_json::from_str(&answer)
            .unwrap_or_else(|e| panic!("the oracle wrote {answer:?} for {line}: {e}"))
    }
}

impl Drop for Oracle {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `None` when the two agree, else a report naming the facts.
fn disagreement(facts: &AccessFacts, lean: &serde_json::Value) -> Option<String> {
    let rust = decide_item_access(facts);
    let rust_json = serde_json::to_value(rust).expect("decision serializes");
    (lean != &rust_json).then(|| {
        format!(
            "the Rust rule and the Lean model disagree\n  Rust: {rust_json}\n  Lean: {lean}\n  facts: {}",
            serde_json::to_string(facts).expect("facts serialize")
        )
    })
}

// ---------------------------------------------------------------------------
// The generator
// ---------------------------------------------------------------------------

const OPERATIONS: [&str; 6] = ["view", "update", "edit", "delete", "create", "publish"];
const ITEM_TYPES: [&str; 3] = ["page", "article", "club"];
const SITE_ROLES: [&str; 4] = ["anonymous user", "authenticated user", "editor", "member"];
const GROUP_ROLE_NAMES: [&str; 3] = ["r1", "r2", "r3"];
const GROUP_PERMISSIONS: [&str; 11] = [
    "view content",
    "view unpublished content",
    "view own unpublished content",
    "update any content",
    "update own content",
    "delete any content",
    "delete own content",
    "view group",
    "view unpublished group",
    "update group",
    "delete group",
];
const GOVERNED: [&str; 4] = ["view", "update", "delete", "edit"];

fn uuid() -> impl Strategy<Value = Uuid> {
    prop_oneof![
        Just(Uuid::nil()),
        Just(Uuid::from_u128(7)),
        Just(Uuid::from_u128(9))
    ]
}

/// Every site permission step 4, 5 and 6 can read, plus one that grants
/// nothing.
fn site_permissions() -> Vec<String> {
    let mut all = vec![
        "access content".to_string(),
        "bypass group access".to_string(),
        "view own unpublished content".to_string(),
        "administer site".to_string(),
    ];
    for op in ["view", "update", "edit", "delete", "create"] {
        all.push(format!("{op} any content"));
        all.push(format!("{op} own content"));
        for t in ITEM_TYPES {
            all.push(format!("{op} any {t}"));
            all.push(format!("{op} {t} content"));
            all.push(format!("{op} own {t}"));
        }
    }
    all
}

fn some_of(pool: &[&'static str], max: usize) -> impl Strategy<Value = Vec<String>> {
    prop::collection::vec(prop::sample::select(pool.to_vec()), 0..=max)
        .prop_map(|v| v.into_iter().map(str::to_string).collect())
}

fn viewer() -> impl Strategy<Value = ViewerFacts> {
    let perms = prop::collection::vec(prop::sample::select(site_permissions()), 0..=4);
    (
        uuid(),
        prop::bool::weighted(0.6),
        prop::bool::weighted(0.05),
        prop::bool::weighted(0.05),
        perms,
        prop::bool::weighted(0.5),
        prop::bool::weighted(0.15),
        prop::bool::weighted(0.2),
        some_of(&SITE_ROLES, 2),
    )
        .prop_map(
            |(
                id,
                authenticated,
                admin,
                background,
                mut permissions,
                access,
                bypass,
                own,
                roles,
            )| {
                // Common enough to matter, rare enough not to decide everything.
                if access {
                    permissions.push("access content".to_string());
                }
                if bypass {
                    permissions.push("bypass group access".to_string());
                }
                if own {
                    permissions.push("view own unpublished content".to_string());
                }
                ViewerFacts {
                    id,
                    authenticated,
                    admin,
                    background,
                    permissions,
                    site_roles: roles,
                }
            },
        )
}

fn item() -> impl Strategy<Value = ItemFacts> {
    (
        uuid(),
        prop::sample::select(ITEM_TYPES.to_vec()),
        uuid(),
        prop::bool::weighted(0.5),
    )
        .prop_map(|(id, t, author_id, published)| ItemFacts {
            id,
            item_type: t.to_string(),
            author_id,
            published,
        })
}

fn stage() -> impl Strategy<Value = StageFacts> {
    let visibility = prop_oneof![
        3 => Just(StageVisibilityFact::Public),
        2 => Just(StageVisibilityFact::Accessible),
        4 => Just(StageVisibilityFact::Internal),
    ];
    prop_oneof![
        1 => Just(StageFacts::Missing),
        12 => (prop::sample::select(vec!["live", "draft", "review"]), visibility).prop_map(
            |(name, visibility)| StageFacts::Found {
                machine_name: name.to_string(),
                visibility,
            }
        ),
    ]
}

fn scope() -> impl Strategy<Value = RoleScope> {
    prop_oneof![
        Just(RoleScope::Outsider),
        Just(RoleScope::Insider),
        Just(RoleScope::Individual)
    ]
}

fn group_role() -> impl Strategy<Value = GroupRoleFacts> {
    (
        prop::sample::select(GROUP_ROLE_NAMES.to_vec()),
        scope(),
        some_of(&SITE_ROLES[..3], 2),
        prop::bool::weighted(0.1),
        some_of(&GROUP_PERMISSIONS, 3),
    )
        .prop_map(
            |(name, scope, site_roles, admin, permissions)| GroupRoleFacts {
                name: name.to_string(),
                scope,
                site_roles,
                admin,
                permissions,
            },
        )
}

fn group_type() -> impl Strategy<Value = GroupTypeFacts> {
    (
        prop::sample::select(vec!["club", "team"]),
        prop::bool::weighted(0.5),
        some_of(&GOVERNED, 3),
        prop::collection::vec(group_role(), 0..=3),
    )
        .prop_map(|(name, private, governs, roles)| GroupTypeFacts {
            machine_name: name.to_string(),
            private,
            governs,
            roles,
        })
}

fn standing() -> impl Strategy<Value = Standing> {
    let membership = prop_oneof![
        Just(Membership::NotMember),
        Just(Membership::Pending),
        Just(Membership::Invited),
        Just(Membership::Active),
    ];
    (membership, some_of(&GROUP_ROLE_NAMES, 2))
        .prop_map(|(membership, roles)| Standing { membership, roles })
}

fn groups() -> impl Strategy<Value = GroupAccessFacts> {
    let read = (
        prop::option::weighted(0.2, group_type()),
        standing(),
        prop::bool::weighted(0.75),
        prop::collection::vec(
            (group_type(), standing()).prop_map(|(group_type, standing)| GroupStanding {
                group_type,
                standing,
            }),
            0..=3,
        ),
    )
        .prop_map(|(own_type, own_standing, listed_as_content, groups)| {
            GroupAccessFacts::Read {
                own_type,
                own_standing,
                listed_as_content,
                groups,
            }
        });
    prop_oneof![1 => Just(GroupAccessFacts::Unreadable), 9 => read]
}

fn plugins() -> impl Strategy<Value = Vec<PluginVerdict>> {
    let verdict = prop_oneof![
        Just(PluginVerdict::Grant),
        Just(PluginVerdict::Deny),
        Just(PluginVerdict::Neutral),
    ];
    prop::collection::vec(verdict, 0..=3)
}

fn facts() -> impl Strategy<Value = AccessFacts> {
    (
        prop_oneof![
            4 => Just("view"),
            3 => prop::sample::select(OPERATIONS.to_vec()),
        ],
        viewer(),
        item(),
        stage(),
        groups(),
        plugins(),
        prop::bool::weighted(0.3),
    )
        .prop_map(|(op, viewer, mut item, stage, groups, plugins, own)| {
            // The viewer's own item, more often than three ids would give.
            if own {
                item.author_id = viewer.id;
            }
            AccessFacts {
                operation: op.to_string(),
                viewer,
                item,
                stage,
                groups,
                plugins,
            }
        })
}

// ---------------------------------------------------------------------------
// What the generated cases covered
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Counts {
    cases: u64,
    steps: BTreeMap<String, u64>,
    private_group: u64,
    internal_stage: u64,
    plugin_deny: u64,
    unpublished: u64,
}

impl Counts {
    fn add(&mut self, facts: &AccessFacts, decision: AccessDecision) {
        self.cases += 1;
        *self
            .steps
            .entry(format!("{:?}", decision.step))
            .or_default() += 1;
        if let GroupAccessFacts::Read {
            own_type, groups, ..
        } = &facts.groups
        {
            if own_type.as_ref().is_some_and(|t| t.private)
                || groups.iter().any(|g| g.group_type.private)
            {
                self.private_group += 1;
            }
        }
        if matches!(
            facts.stage,
            StageFacts::Found {
                visibility: StageVisibilityFact::Internal,
                ..
            }
        ) {
            self.internal_stage += 1;
        }
        if facts.plugins.contains(&PluginVerdict::Deny) {
            self.plugin_deny += 1;
        }
        if !facts.item.published {
            self.unpublished += 1;
        }
    }
}

const EVERY_STEP: [AccessStep; 13] = [
    AccessStep::Bypass,
    AccessStep::StageMissing,
    AccessStep::InternalStageAnonymous,
    AccessStep::GroupUnreadable,
    AccessStep::GroupAllow,
    AccessStep::GroupDeny,
    AccessStep::PublishedFastPath,
    AccessStep::PluginDeny,
    AccessStep::PluginGrant,
    AccessStep::RoleAny,
    AccessStep::RoleOwn,
    AccessStep::RoleOwnUnpublished,
    AccessStep::NoGrant,
];

// ---------------------------------------------------------------------------
// The tests
// ---------------------------------------------------------------------------

#[test]
fn the_rust_rule_and_the_lean_model_agree_on_generated_facts() {
    let Some(oracle) = Oracle::start() else {
        return;
    };
    let oracle = RefCell::new(oracle);
    let counts = RefCell::new(Counts::default());
    // PROPTEST_CASES sets the number of cases (256 when unset).
    let config = Config {
        failure_persistence: None,
        ..Config::default()
    };
    let cases = config.cases;
    let mut runner = TestRunner::new(config);
    let result = runner.run(&facts(), |facts| {
        let lean = oracle.borrow_mut().ask(&facts);
        counts.borrow_mut().add(&facts, decide_item_access(&facts));
        match disagreement(&facts, &lean) {
            None => Ok(()),
            Some(report) => Err(TestCaseError::fail(report)),
        }
    });
    if let Err(e) = result {
        panic!("{e}");
    }

    let counts = counts.into_inner();
    let pct = |n: u64| 100.0 * n as f64 / counts.cases as f64;
    println!(
        "{} generated cases ({cases} asked for), each answered alike by Rust and Lean",
        counts.cases
    );
    println!("cases per deciding step:");
    for step in EVERY_STEP {
        let n = counts.steps.get(&format!("{step:?}")).copied().unwrap_or(0);
        println!("  {:<24} {n:>9}  {:>5.1}%", format!("{step:?}"), pct(n));
    }
    println!("cases with:");
    for (what, n) in [
        ("a private group type", counts.private_group),
        ("an Internal stage", counts.internal_stage),
        ("a plugin Deny", counts.plugin_deny),
        ("an unpublished item", counts.unpublished),
    ] {
        println!("  {what:<24} {n:>9}  {:>5.1}%", pct(n));
        assert!(
            pct(n) >= 25.0,
            "the generator should give {what} in a quarter of cases, not {:.1}%",
            pct(n)
        );
    }
    // Every step is reached once the run is big enough to expect it.
    if counts.cases >= 2000 {
        for step in EVERY_STEP {
            assert!(
                counts.steps.contains_key(&format!("{step:?}")),
                "no generated case was decided by {step:?}"
            );
        }
    }
}

#[derive(Deserialize)]
struct Case {
    name: String,
    facts: AccessFacts,
    expected: AccessDecision,
}

#[test]
fn the_lean_model_gives_every_hand_written_case_its_expected_answer() {
    let Some(mut oracle) = Oracle::start() else {
        return;
    };
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/access_cases.json"
    );
    let text = std::fs::read_to_string(path).expect("read the access cases");
    let cases: Vec<Case> = serde_json::from_str(&text).expect("the cases parse");
    assert!(!cases.is_empty());
    let mut wrong = Vec::new();
    for case in &cases {
        let lean = oracle.ask(&case.facts);
        let expected = serde_json::to_value(case.expected).expect("serializes");
        if lean != expected {
            wrong.push(format!("{}: expected {expected}, Lean {lean}", case.name));
        }
        if let Some(report) = disagreement(&case.facts, &lean) {
            wrong.push(format!("{}: {report}", case.name));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
    println!(
        "{} hand written cases, each answered as expected by Lean",
        cases.len()
    );
}

#[test]
fn the_lean_oracle_prints_the_checked_in_schema() {
    let Ok(bin) = std::env::var("TROVATO_SPEC_BIN") else {
        eprintln!("skipped: TROVATO_SPEC_BIN is not set");
        return;
    };
    let out = Command::new(&bin)
        .arg("--schema")
        .output()
        .expect("run trovato_spec --schema");
    assert!(out.status.success(), "trovato_spec --schema failed");
    let printed = String::from_utf8(out.stdout).expect("UTF-8");
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../verification/schema.txt");
    let file = std::fs::read_to_string(path).expect("read verification/schema.txt");
    assert_eq!(
        printed, file,
        "verification/schema.txt is not what the Lean model prints; regenerate it with \
         `cd verification && lake exe trovato_spec --schema > schema.txt`"
    );
}
