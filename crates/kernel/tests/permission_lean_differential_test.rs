#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The Rust permission model against its Lean model (B400c).
//!
//! `verification/Trovato/Permissions.lean` models `permission_model.rs`
//! (B402) and the scope table of `auth_scope.rs` (B419c);
//! `verification/Trovato/PermissionsTheorems.lean` proves what they
//! guarantee. Those proofs carry over to the Rust only as far as the two give
//! the same answers, and this test checks that: it starts the model's oracle,
//! `trovato_spec --permissions`, streams generated principals, role grants,
//! scopes and permission names to it one JSON line at a time, and compares
//! each answer with what [`Principal`], [`effective_permissions`], [`may`],
//! [`required_scope`] and [`is_write_permission`] say.
//!
//! Skipped (each test returns at once, passing) unless `TROVATO_SPEC_BIN`
//! names the oracle. CI's Lean job always sets it:
//!
//! ```sh
//! cd verification && lake build
//! TROVATO_SPEC_BIN=$PWD/.lake/build/bin/trovato_spec PROPTEST_CASES=20000 \
//!   cargo test -p trovato-kernel --test permission_lean_differential_test -- --nocapture
//! ```
//!
//! A mismatch prints the case as JSON: feed that line to
//! `trovato_spec --permissions` to see the model's answer.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use proptest::prelude::*;
use proptest::test_runner::{Config, TestCaseError, TestRunner};
use serde_json::{Value, json};
use trovato_kernel::auth_scope::{READ_PERMISSIONS, Scope, WRITE_PERMISSIONS, required_scope};
use trovato_kernel::models::role::well_known;
use trovato_kernel::permission_model::{
    Kind, Principal, RoleGrants, RoleId, effective_permissions, is_write_permission, may,
};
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
            .arg("--permissions")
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

    /// The model's answer to one case.
    fn ask(&mut self, case: &Value) -> Value {
        let line = case.to_string();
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

// ---------------------------------------------------------------------------
// The wire format the oracle reads
// ---------------------------------------------------------------------------

/// The principal as `trovato_spec --permissions` reads it. The match is
/// exhaustive, so a new [`Kind`] fails to build here until the model and this
/// encoder learn it.
fn principal_json(p: &Principal) -> Value {
    let (kind, roles): (&str, Vec<String>) = match &p.kind {
        Kind::Anonymous => ("anonymous", Vec::new()),
        Kind::User { roles } => ("user", roles.iter().map(Uuid::to_string).collect()),
        Kind::Admin { roles } => ("admin", roles.iter().map(Uuid::to_string).collect()),
        Kind::System { roles } => ("system", roles.iter().map(Uuid::to_string).collect()),
    };
    let token = p
        .token
        .as_ref()
        .map(|s| s.iter().map(|s| scope_name(*s)).collect::<Vec<_>>());
    json!({ "kind": kind, "roles": roles, "token": token })
}

/// A scope's stored name. Exhaustive, like [`principal_json`], so a new
/// [`Scope`] fails to build here until the model learns it.
fn scope_name(s: Scope) -> &'static str {
    match s {
        Scope::ContentRead | Scope::ContentWrite | Scope::Full => s.as_str(),
    }
}

/// The role grants as a list of `[role id, [permission, ...]]`.
fn grants_json(g: &RoleGrants) -> Value {
    Value::Array(
        g.iter()
            .map(|(role, perms)| json!([role.to_string(), perms.iter().collect::<Vec<_>>()]))
            .collect(),
    )
}

// ---------------------------------------------------------------------------
// The generator
// ---------------------------------------------------------------------------

/// Permission names: every name the scope table lists, every shape its parser
/// reads, near misses of each, and the plugin and AI names that need `full`.
fn named_permissions() -> Vec<String> {
    let mut all: Vec<String> = READ_PERMISSIONS
        .iter()
        .chain(WRITE_PERMISSIONS)
        .map(|s| (*s).to_string())
        .collect();
    for p in [
        "administer site",
        "administer users",
        "access administration pages",
        "use editorial transition",
        "use ai",
        "use ai chat",
        "plugin_x write thing",
        "plugin_x view thing",
        "bypass group access",
        "post",
        "edit",
        "view",
        "view ",
        "view  content",
        "view any ",
        "view any",
        "create any page",
        "create own page",
        "create page content",
        "create content please",
        "view Page content",
        "view page2 content",
        "view pa-ge content",
        "edit any page_2",
        "edit any page extra",
        "update own article",
        "update article content",
        "delete own club",
        "publish page content",
        "view any content",
        "view own content",
        "postal",
        "unedited",
        "",
        " ",
        "view é content",
    ] {
        all.push(p.to_string());
    }
    for op in ["view", "create", "edit", "update", "delete"] {
        for t in ["page", "article", "content"] {
            all.push(format!("{op} any {t}"));
            all.push(format!("{op} own {t}"));
            all.push(format!("{op} {t} content"));
        }
    }
    all
}

/// A permission: a named one, a shape the parser reads put together from
/// words, or free text over the characters the parser cares about.
fn permission() -> impl Strategy<Value = String> {
    const OPS: &[&str] = &[
        "view",
        "create",
        "edit",
        "update",
        "delete",
        "use",
        "post",
        "administer",
    ];
    const MIDDLE: &[&str] = &["any", "own", "page", "a_1", "Page", "x", "", "any page"];
    const LAST: &[&str] = &["content", "page", "article", "c_2", "", "Content"];
    const CHARS: &[char] = &['a', 'n', 'y', 'v', 'e', 'w', '_', ' ', ' ', 'A', '1', 'é'];
    prop_oneof![
        4 => prop::sample::select(named_permissions()),
        1 => (
            prop::sample::select(OPS),
            prop::option::of(prop::sample::select(MIDDLE)),
            prop::option::of(prop::sample::select(LAST)),
        )
            .prop_map(|(op, middle, last)| {
                let mut s = op.to_string();
                for part in [middle, last].into_iter().flatten() {
                    s.push(' ');
                    s.push_str(part);
                }
                s
            }),
        1 => prop::collection::vec(prop::sample::select(CHARS), 0..12)
            .prop_map(|cs| cs.into_iter().collect::<String>()),
    ]
}

fn role_ids() -> Vec<RoleId> {
    let mut ids = vec![
        well_known::ANONYMOUS_ROLE_ID,
        well_known::AUTHENTICATED_ROLE_ID,
    ];
    ids.extend((10u128..14).map(Uuid::from_u128));
    ids
}

/// Role grants: each role, configured or not, grants a few permissions.
fn grants() -> impl Strategy<Value = RoleGrants> {
    proptest::collection::vec(
        proptest::option::weighted(0.8, proptest::collection::btree_set(permission(), 0..6)),
        6,
    )
    .prop_map(|sets| {
        role_ids()
            .into_iter()
            .zip(sets)
            .filter_map(|(r, s)| s.map(|s| (r, s)))
            .collect::<RoleGrants>()
    })
}

fn assigned() -> impl Strategy<Value = BTreeSet<RoleId>> {
    proptest::sample::subsequence(role_ids(), 0..=6).prop_map(|v| v.into_iter().collect())
}

fn scopes() -> impl Strategy<Value = BTreeSet<Scope>> {
    proptest::sample::subsequence(
        vec![Scope::ContentRead, Scope::ContentWrite, Scope::Full],
        0..=3,
    )
    .prop_map(|v| v.into_iter().collect())
}

fn principal() -> impl Strategy<Value = Principal> {
    (0u8..4, assigned(), proptest::option::of(scopes())).prop_map(|(k, roles, token)| {
        let kind = match k {
            0 => Kind::Anonymous,
            1 => Kind::User { roles },
            2 => Kind::Admin { roles },
            _ => Kind::System { roles },
        };
        Principal { kind, token }
    })
}

/// One case: a principal, the site's role grants, the permissions asked
/// about (some the roles grant, some not) and the plugin declared writes.
#[derive(Debug, Clone)]
struct Case {
    principal: Principal,
    grants: RoleGrants,
    permissions: Vec<String>,
    declared: BTreeSet<String>,
}

fn case() -> impl Strategy<Value = Case> {
    (
        principal(),
        grants(),
        proptest::collection::vec(permission(), 1..6),
        proptest::sample::subsequence(
            vec!["plugin_x write thing", "plugin_x view thing", "use ai"],
            0..=2,
        ),
    )
        .prop_map(|(principal, grants, mut permissions, declared)| {
            // Ask about what the roles grant as often as about anything else.
            let granted: Vec<String> = grants.values().flatten().take(4).cloned().collect();
            permissions.extend(granted);
            Case {
                principal,
                grants,
                permissions,
                declared: declared.into_iter().map(str::to_string).collect(),
            }
        })
}

impl Case {
    fn to_json(&self) -> Value {
        json!({
            "principal": principal_json(&self.principal),
            "role_grants": grants_json(&self.grants),
            "permissions": self.permissions,
            "plugin_declared": self.declared.iter().collect::<Vec<_>>(),
        })
    }
}

// ---------------------------------------------------------------------------
// Comparing
// ---------------------------------------------------------------------------

/// A JSON array of strings as a set: the model's lists may repeat and order
/// as they like, the Rust's are sets.
fn string_set(v: &Value) -> Option<BTreeSet<String>> {
    v.as_array()?
        .iter()
        .map(|s| s.as_str().map(str::to_string))
        .collect()
}

/// `None` when the Rust and the model agree on `case`, else a report.
fn disagreement(case: &Case, lean: &Value) -> Option<String> {
    let p = &case.principal;
    let g = &case.grants;
    let rust_roles: BTreeSet<String> = p.roles().iter().map(Uuid::to_string).collect();
    let rust_effective = effective_permissions(p, g);
    let mut problems = Vec::new();
    if lean.get("error").is_some() {
        problems.push(format!("the oracle refused the case: {lean}"));
    }
    if string_set(&lean["roles"]) != Some(rust_roles.clone()) {
        problems.push(format!("roles: Rust {rust_roles:?}"));
    }
    if string_set(&lean["effective"]) != Some(rust_effective.clone()) {
        problems.push(format!("effective permissions: Rust {rust_effective:?}"));
    }
    let scalar = [
        ("ceiling", json!(p.ceiling().map(scope_name))),
        ("is_admin", json!(p.is_admin())),
        ("is_background", json!(p.is_background())),
        ("bypasses_access", json!(p.bypasses_access())),
    ];
    for (name, rust) in scalar {
        if lean[name] != rust {
            problems.push(format!("{name}: Rust {rust}"));
        }
    }
    let per_permission = [
        (
            "may",
            case.permissions
                .iter()
                .map(|q| json!(may(p, g, q)))
                .collect::<Vec<_>>(),
        ),
        (
            "in_scope",
            case.permissions
                .iter()
                .map(|q| json!(p.in_scope(q)))
                .collect(),
        ),
        (
            "required_scope",
            case.permissions
                .iter()
                .map(|q| json!(scope_name(required_scope(q))))
                .collect(),
        ),
        (
            "is_write",
            case.permissions
                .iter()
                .map(|q| json!(is_write_permission(q, &case.declared)))
                .collect(),
        ),
    ];
    for (name, rust) in per_permission {
        let rust = Value::Array(rust);
        if lean[name] != rust {
            problems.push(format!("{name}: Rust {rust}"));
        }
    }
    (!problems.is_empty()).then(|| {
        format!(
            "the Rust permission model and the Lean model disagree\n  {}\n  Lean: {lean}\n  case: {}",
            problems.join("\n  "),
            case.to_json()
        )
    })
}

/// What the generated cases covered.
#[derive(Default)]
struct Counts {
    cases: u64,
    /// Per kind: anonymous, user, admin, system.
    kinds: [u64; 4],
    token: u64,
    narrow_admin: u64,
    may_true: u64,
    may_false: u64,
    /// A permission a role grants that the token's scope drops.
    dropped_by_scope: u64,
    scopes: [u64; 3],
    write: u64,
}

impl Counts {
    fn add(&mut self, case: &Case) {
        let p = &case.principal;
        self.cases += 1;
        self.kinds[match p.kind {
            Kind::Anonymous => 0,
            Kind::User { .. } => 1,
            Kind::Admin { .. } => 2,
            Kind::System { .. } => 3,
        }] += 1;
        if p.token.is_some() {
            self.token += 1;
        }
        if matches!(p.kind, Kind::Admin { .. }) && !p.is_admin() {
            self.narrow_admin += 1;
        }
        let union: BTreeSet<&String> = p
            .roles()
            .iter()
            .filter_map(|r| case.grants.get(r))
            .flatten()
            .collect();
        for q in &case.permissions {
            if may(p, &case.grants, q) {
                self.may_true += 1;
            } else {
                self.may_false += 1;
            }
            if union.contains(q) && !p.in_scope(q) {
                self.dropped_by_scope += 1;
            }
            self.scopes[match required_scope(q) {
                Scope::ContentRead => 0,
                Scope::ContentWrite => 1,
                Scope::Full => 2,
            }] += 1;
            if is_write_permission(q, &case.declared) {
                self.write += 1;
            }
        }
    }
}

#[test]
fn the_rust_permission_model_and_the_lean_model_agree_on_generated_cases() {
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
    let result = runner.run(&case(), |case| {
        let lean = oracle.borrow_mut().ask(&case.to_json());
        counts.borrow_mut().add(&case);
        match disagreement(&case, &lean) {
            None => Ok(()),
            Some(report) => Err(TestCaseError::fail(report)),
        }
    });
    if let Err(e) = result {
        panic!("{e}");
    }

    let c = counts.into_inner();
    let asked = c.may_true + c.may_false;
    println!(
        "{} generated cases ({cases} asked for), {asked} permissions, each answered alike by Rust and Lean",
        c.cases
    );
    let rows: BTreeMap<&str, (u64, u64)> = BTreeMap::from([
        ("kind anonymous", (c.kinds[0], c.cases)),
        ("kind user", (c.kinds[1], c.cases)),
        ("kind admin", (c.kinds[2], c.cases)),
        ("kind system", (c.kinds[3], c.cases)),
        ("a token", (c.token, c.cases)),
        ("an admin through a narrow token", (c.narrow_admin, c.cases)),
        ("may: true", (c.may_true, asked)),
        ("may: false", (c.may_false, asked)),
        ("a role grant the scope drops", (c.dropped_by_scope, asked)),
        ("needs content:read", (c.scopes[0], asked)),
        ("needs content:write", (c.scopes[1], asked)),
        ("needs full", (c.scopes[2], asked)),
        ("a write", (c.write, asked)),
    ]);
    for (what, (n, of)) in &rows {
        let pct = 100.0 * *n as f64 / (*of).max(1) as f64;
        println!("  {what:<34} {n:>9}  {pct:>5.1}%");
        // Every row is generated in 3% of its cases or more; below 1% in a
        // thousand cases is a generator that stopped making it.
        assert!(
            c.cases < 1000 || pct >= 1.0,
            "the generator should give {what} in more than 1% of cases, not {pct:.1}%"
        );
    }
}

/// The hand picked cases the theorems speak of, so a regression in either
/// side names the property.
#[test]
fn the_lean_model_answers_the_named_cases_as_the_rust_does() {
    let Some(mut oracle) = Oracle::start() else {
        return;
    };
    let editor = Uuid::from_u128(10);
    let grants: RoleGrants = BTreeMap::from([
        (
            well_known::ANONYMOUS_ROLE_ID,
            BTreeSet::from(["access content".to_string(), "post comments".to_string()]),
        ),
        (
            well_known::AUTHENTICATED_ROLE_ID,
            BTreeSet::from(["access content".to_string()]),
        ),
        (
            editor,
            BTreeSet::from([
                "edit any page".to_string(),
                "administer site".to_string(),
                "use ai".to_string(),
            ]),
        ),
    ]);
    let asked: Vec<String> = [
        "access content",
        "post comments",
        "edit any page",
        "administer site",
        "use ai",
        "delete any content",
    ]
    .iter()
    .map(|s| (*s).to_string())
    .collect();
    for principal in [
        Principal::anonymous(),
        Principal::anonymous().with_token([Scope::ContentRead]),
        Principal::user([editor]),
        Principal::user([editor]).with_token([Scope::ContentRead]),
        Principal::user([editor]).with_token([Scope::ContentWrite]),
        Principal::user([editor]).with_token([]),
        Principal::admin([]),
        Principal::admin([]).with_token([Scope::ContentWrite]),
        Principal::admin([]).with_token([Scope::ContentRead, Scope::Full]),
        Principal::system([editor]),
    ] {
        let case = Case {
            principal,
            grants: grants.clone(),
            permissions: asked.clone(),
            declared: BTreeSet::new(),
        };
        let lean = oracle.ask(&case.to_json());
        if let Some(report) = disagreement(&case, &lean) {
            panic!("{report}");
        }
    }
}
