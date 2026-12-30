#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The Rust Gather paging plan and field filter against their Lean models
//! (B400b).
//!
//! `verification/Trovato/GatherPaging.lean` and `FieldFilter.lean` model the
//! paging plan of an access checked Gather (`gather/paging.rs`) and the field
//! filter (`gather/access.rs`), and prove what they guarantee. The proofs
//! carry over to the Rust only as far as the two agree, and this test is where
//! that is checked. It starts the oracle, `trovato_spec --paging` and
//! `--fields`, streams generated cases to it one JSON line at a time, and
//! compares each answer with the Rust's: the plan's page, flags and totals,
//! and the filtered row. The visibility of each row is the Rust access
//! decision on its facts in the Rust arm and the Lean one in the Lean arm.
//!
//! The paging cases have heavy sort key ties, mostly allowed and mostly denied
//! viewers, and more rows than the scan cap; the rows reach both sides in a
//! shuffled order and each side sorts them by `ORDER BY key, id` itself.
//!
//! Skipped (each oracle test returns at once, passing) unless
//! `TROVATO_SPEC_BIN` names the oracle, so `cargo test` without Lean still
//! passes. CI's Lean job always sets it:
//!
//! ```sh
//! cd verification && lake build
//! TROVATO_SPEC_BIN=$PWD/.lake/build/bin/trovato_spec PROPTEST_CASES=20000 \
//!   cargo test -p trovato-kernel --test gather_lean_differential_test -- --nocapture
//! ```
//!
//! A mismatch prints the case as JSON: feed that line to `trovato_spec
//! --paging` (or `--fields`) and to the Rust to see which is wrong.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use proptest::prelude::*;
use proptest::test_runner::{Config, TestCaseError, TestRunner};
use serde_json::{Value, json};
use trovato_kernel::access::{
    AccessFacts, GroupAccessFacts, ItemFacts, StageFacts, ViewerFacts, decide_item_access,
};
use trovato_kernel::gather::GatherAccessConfig;
use trovato_kernel::gather::lean_spec::{
    SpecPage, SpecRow, filter_gather_row, plan_bare_page, plugin_access_fields, rank_order,
    rebuilt_item,
};
use trovato_kernel::gather::types::QueryField;
use uuid::Uuid;

/// The oracle, started once per test.
struct Oracle {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Oracle {
    /// `None` when `TROVATO_SPEC_BIN` is not set.
    fn start(mode: &str) -> Option<Self> {
        let Ok(bin) = std::env::var("TROVATO_SPEC_BIN") else {
            eprintln!("skipped: TROVATO_SPEC_BIN is not set (see verification/README.md)");
            return None;
        };
        let mut child = Command::new(&bin)
            .arg(mode)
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

fn config() -> Config {
    Config {
        failure_persistence: None,
        ..Config::default()
    }
}

// ---------------------------------------------------------------------------
// Paging
// ---------------------------------------------------------------------------

/// How the viewer sees the rows: the facts of one row, given whether it is
/// to be visible. A visible row is a published item an anonymous viewer with
/// `access content` reads, or any item an administrator reads; a hidden row
/// is one the same anonymous viewer may not read: an unpublished item (an even
/// id) or a published item of a kind other than content (an odd id). The
/// facts name no item (the nil id): nothing in them reads it, and rows with
/// the same facts share one entry of the case's facts table.
fn row_facts(id: u64, visible: bool, admin: bool) -> AccessFacts {
    AccessFacts {
        operation: "view".to_string(),
        viewer: ViewerFacts {
            id: Uuid::nil(),
            authenticated: admin,
            admin,
            background: false,
            permissions: vec!["access content".to_string()],
            site_roles: vec![],
        },
        item: ItemFacts {
            id: Uuid::nil(),
            item_type: "page".to_string(),
            author_id: Uuid::nil(),
            published: visible || id % 2 == 1,
            kind: if !visible && id % 2 == 1 { 2 } else { 0 },
            used_by_viewable: false,
            host_viewable: false,
            tag_owned: false,
            owner_permission: false,
            menu_permission: None,
            target_viewable: false,
            original: None,
            tile_permission: None,
            account_active: false,
        },
        stage: StageFacts::live(),
        groups: GroupAccessFacts::none(),
        plugins: vec![],
    }
}

/// A paging case: the rows in the order the database might hand them over,
/// each with its facts, and what is asked.
#[derive(Debug, Clone)]
struct PagingCase {
    rows: Vec<(u64, i64, AccessFacts)>,
    page: u32,
    size: u32,
    cfg: GatherAccessConfig,
}

impl PagingCase {
    /// The case as one oracle line. Each distinct facts value is written once,
    /// in `facts_table`, and a row names its entry by index, so a case of
    /// hundreds of rows stays a short line.
    fn to_json(&self) -> Value {
        let mut table: Vec<&AccessFacts> = Vec::new();
        let rows: Vec<Value> = self
            .rows
            .iter()
            .map(|(id, key, facts)| {
                let index = table.iter().position(|f| *f == facts).unwrap_or_else(|| {
                    table.push(facts);
                    table.len() - 1
                });
                json!({"id": id, "key": key, "facts": index})
            })
            .collect();
        json!({
            "facts_table": table,
            "rows": rows,
            "page": self.page,
            "size": self.size,
            "fetch_factor": self.cfg.fetch_factor,
            "max_scan": self.cfg.max_scan,
            "max_rounds": self.cfg.max_backfill_rounds,
        })
    }

    /// The rows in `ORDER BY key, id` order, each with the Rust access
    /// decision on its facts.
    fn ranked(&self) -> Vec<SpecRow> {
        let mut rows: Vec<SpecRow> = self
            .rows
            .iter()
            .map(|(id, key, facts)| SpecRow {
                id: *id,
                key: *key,
                visible: decide_item_access(facts).allowed,
            })
            .collect();
        rank_order(&mut rows);
        rows
    }
}

fn paging_case() -> impl Strategy<Value = PagingCase> {
    // How many rows: none, a few, around a small scan cap, well past it.
    let count =
        prop_oneof![1 => Just(0usize), 4 => 1usize..=30, 4 => 20usize..=90, 1 => 90usize..=220];
    // Sort keys: all tied, heavy ties, a few ties, none.
    let key_range = prop_oneof![Just(0i64), Just(2), Just(5), Just(1000)];
    // The share of rows the viewer sees: mostly denied, mixed, mostly allowed,
    // all, none.
    let rate = prop_oneof![
        Just(0u32),
        Just(5),
        Just(50),
        Just(95),
        Just(100),
        0u32..=100
    ];
    (
        count,
        key_range,
        rate,
        any::<bool>(),
        1u32..=9,
        1u32..=7,
        (1u32..=3, 1u32..=45, 1u32..=6),
    )
        .prop_flat_map(
            |(n, key_range, rate, admin, page, size, (factor, max_scan, rounds))| {
                // A distinct id for each row, handed over in a random order.
                // A subsequence, not a set of draws, so no draw is rejected.
                let ids =
                    prop::sample::subsequence((1u64..=400).collect::<Vec<_>>(), n).prop_shuffle();
                let flags = prop::collection::vec(0u32..100, n..=n);
                let keys = prop::collection::vec(0..=key_range, n..=n);
                (
                    ids,
                    flags,
                    keys,
                    Just((admin, rate, page, size, factor, max_scan, rounds)),
                )
            },
        )
        .prop_map(
            |(ids, flags, keys, (admin, rate, page, size, factor, max_scan, rounds))| {
                let rows = ids
                    .iter()
                    .zip(flags)
                    .zip(keys)
                    .map(|((id, flag), key)| {
                        (*id, key, row_facts(*id, flag < rate || admin, admin))
                    })
                    .collect();
                PagingCase {
                    rows,
                    page,
                    size,
                    cfg: GatherAccessConfig {
                        fetch_factor: factor,
                        max_scan,
                        max_backfill_rounds: rounds,
                        semantic_search_max: 500,
                    },
                }
            },
        )
}

/// What the Lean answer says, as the Rust's types.
fn lean_page(answer: &Value) -> (SpecPage, Vec<u64>, bool) {
    assert!(
        answer.get("error").is_none(),
        "the oracle refused: {answer}"
    );
    let ids = |key: &str| -> Vec<u64> {
        answer[key]
            .as_array()
            .unwrap_or_else(|| panic!("{key} in {answer}"))
            .iter()
            .map(|v| v.as_u64().expect("an id"))
            .collect()
    };
    (
        SpecPage {
            ids: ids("ids"),
            capped: answer["capped"].as_bool().expect("capped"),
            total: answer["total"].as_u64().expect("total"),
            total_is_lower_bound: answer["total_is_lower_bound"].as_bool().expect("lb"),
        },
        ids("expected"),
        answer["in_region"].as_bool().expect("in_region"),
    )
}

/// Check one case against the oracle: the plan agrees with the model, the
/// model's page is filter then paginate where the theorem says, and the
/// Rust's own reference agrees.
fn check_paging(oracle: &mut Oracle, case: &PagingCase, ranked: &[SpecRow]) -> Result<(), String> {
    let line = case.to_json();
    let (lean, expected, in_region) = lean_page(&oracle.ask(&line));
    let rust = plan_bare_page(ranked, case.page, case.size, case.cfg);
    let fail = |what: &str| {
        Err(format!(
            "{what}\n  Rust: {rust:?}\n  Lean: {lean:?}\n  expected page: {expected:?}\n  case: {line}"
        ))
    };
    if rust != lean {
        return fail("the Rust plan and the Lean model disagree");
    }
    // The reference, in Rust: filter by the decision, then paginate.
    let visible: Vec<u64> = ranked.iter().filter(|r| r.visible).map(|r| r.id).collect();
    let start = ((case.page - 1) * case.size) as usize;
    let reference: Vec<u64> = visible
        .iter()
        .skip(start)
        .take(case.size as usize)
        .copied()
        .collect();
    if reference != expected {
        return fail("the Lean filter then paginate and the Rust one disagree");
    }
    if in_region {
        if rust.ids != reference || rust.capped {
            return fail("a page in the region is not filter then paginate");
        }
    } else if !(reference.starts_with(&rust.ids) && rust.capped && rust.total_is_lower_bound) {
        return fail("a page past the scan cap is not a flagged prefix of the page");
    }
    if rust.ids.iter().any(|id| !visible.contains(id)) {
        return fail("a denied row escaped");
    }
    Ok(())
}

#[test]
fn the_rust_paging_plan_and_the_lean_model_agree() {
    let Some(oracle) = Oracle::start("--paging") else {
        return;
    };
    let oracle = RefCell::new(oracle);
    let stats = RefCell::new([0u64; 3]);
    let cfg = config();
    let cases = cfg.cases;
    let result = TestRunner::new(cfg).run(&paging_case(), |case| {
        let mut s = stats.borrow_mut();
        s[0] += 1;
        let ranked = case.ranked();
        let lean_cap = case.rows.len() > case.cfg.max_scan as usize;
        s[1] += u64::from(lean_cap);
        let ties = ranked.windows(2).any(|w| w[0].key == w[1].key);
        s[2] += u64::from(ties);
        drop(s);
        check_paging(&mut oracle.borrow_mut(), &case, &ranked).map_err(TestCaseError::fail)
    });
    if let Err(e) = result {
        panic!("{e}");
    }
    let s = stats.into_inner();
    println!(
        "{} paging cases ({cases} asked for), {} with more rows than the scan cap, {} with tied sort keys",
        s[0], s[1], s[2]
    );
    assert!(
        s[0] < 1000 || (s[1] * 10 >= s[0] && s[2] * 2 >= s[0]),
        "the generator should reach past the cap and tie keys often"
    );
}

/// B399's recorded counterexample (`proptest-regressions/gather/paging.txt`:
/// 1,001 rows, all visible, one a page, the default bounds), replayed through
/// the model on pages either side of the scan cap.
#[test]
fn b399s_recorded_counterexample_agrees_with_the_model() {
    let Some(mut oracle) = Oracle::start("--paging") else {
        return;
    };
    let rows: Vec<(u64, i64, AccessFacts)> = (1..=1001u64)
        .map(|id| (id, 0, row_facts(id, true, false)))
        .collect();
    for page in [1, 2, 500, 999, 1000, 1001, 1002] {
        let case = PagingCase {
            rows: rows.clone(),
            page,
            size: 1,
            cfg: GatherAccessConfig::default(),
        };
        check_paging(&mut oracle, &case, &case.ranked())
            .unwrap_or_else(|e| panic!("page {page}: {e}"));
    }
    // Every other row visible, 2,000 rows: page 51 of 10 holds visible rows
    // 500 to 509 (the test B399 kept for a repeated page).
    let rows: Vec<(u64, i64, AccessFacts)> = (1..=2000u64)
        .map(|id| (id, 0, row_facts(id, id % 2 == 1, false)))
        .collect();
    for page in [1, 50, 51, 52, 100, 101, 102] {
        let case = PagingCase {
            rows: rows.clone(),
            page,
            size: 10,
            cfg: GatherAccessConfig::default(),
        };
        check_paging(&mut oracle, &case, &case.ranked())
            .unwrap_or_else(|e| panic!("page {page}: {e}"));
    }
}

/// Two visible rows a whole scan apart, two a page: B399's cut short page.
#[test]
fn a_page_cut_short_by_the_scan_agrees_with_the_model() {
    let Some(mut oracle) = Oracle::start("--paging") else {
        return;
    };
    let rows: Vec<(u64, i64, AccessFacts)> = (1..=1500u64)
        .map(|id| (id, 0, row_facts(id, id == 1 || id == 1001, false)))
        .collect();
    for page in [1, 2] {
        let case = PagingCase {
            rows: rows.clone(),
            page,
            size: 2,
            cfg: GatherAccessConfig::default(),
        };
        check_paging(&mut oracle, &case, &case.ranked())
            .unwrap_or_else(|e| panic!("page {page}: {e}"));
    }
}

// ---------------------------------------------------------------------------
// The field filter
// ---------------------------------------------------------------------------

const FIELD_NAMES: [&str; 5] = ["a", "b", "c", "d", "e"];

/// One projection: a plain column, a `fields.x` path (nested ones too), or the
/// whole `fields` column, with or without a label.
fn projection() -> impl Strategy<Value = (String, Option<String>)> {
    let name = prop_oneof![
        3 => prop::sample::select(FIELD_NAMES.to_vec()).prop_map(|n| format!("fields.{n}")),
        1 => prop::sample::select(FIELD_NAMES.to_vec())
            .prop_map(|n| format!("fields.{n}.sub")),
        1 => Just("fields".to_string()),
        2 => prop::sample::select(vec!["title", "status", "created"]).prop_map(str::to_string),
    ];
    let label = prop_oneof![
        2 => Just(None),
        1 => prop::sample::select(vec!["x", "y", "title", "a"]).prop_map(|l| Some(l.to_string())),
    ];
    (name, label)
}

#[derive(Debug, Clone)]
struct FieldsCase {
    fields: Vec<(String, Option<String>)>,
    denied: Vec<String>,
    has_type: bool,
    row: Value,
}

fn fields_case() -> impl Strategy<Value = FieldsCase> {
    let fields = prop::collection::vec(projection(), 0..=4);
    let denied = prop::collection::vec(prop::sample::select(FIELD_NAMES.to_vec()), 0..=3);
    let nested = prop::collection::btree_map(
        prop::sample::select(FIELD_NAMES.to_vec()).prop_map(str::to_string),
        any::<u8>(),
        0..=5,
    );
    (
        fields,
        denied,
        prop::bool::weighted(0.9),
        nested,
        any::<u8>(),
    )
        .prop_map(|(fields, denied, has_type, nested, scalar)| {
            let fields: Vec<(String, Option<String>)> = fields;
            let mut row = serde_json::Map::new();
            let nested: Value = nested.into_iter().map(|(k, v)| (k, json!(v))).collect();
            if fields.is_empty() {
                // `SELECT item.*`.
                row.insert("id".into(), json!("00000000-0000-0000-0000-000000000001"));
                row.insert("type".into(), json!("page"));
                row.insert("title".into(), json!("t"));
                row.insert("fields".into(), nested.clone());
            } else {
                // The projected keys, and the access columns the builder adds.
                for (name, label) in &fields {
                    let key = if name.starts_with("fields.") {
                        label
                            .clone()
                            .unwrap_or_else(|| name["fields.".len()..].to_string())
                    } else {
                        name.clone()
                    };
                    let value = if name == "fields" {
                        nested.clone()
                    } else {
                        json!(scalar)
                    };
                    row.insert(key, value);
                }
                for (col, value) in [
                    ("id", json!("00000000-0000-0000-0000-000000000001")),
                    ("type", json!("page")),
                    ("status", json!(1)),
                    ("author_id", json!("00000000-0000-0000-0000-000000000002")),
                    ("stage_id", json!("00000000-0000-0000-0000-000000000003")),
                ] {
                    row.entry(col).or_insert(value);
                }
            }
            FieldsCase {
                fields,
                denied: denied.into_iter().map(str::to_string).collect(),
                has_type,
                row: Value::Object(row),
            }
        })
}

fn query_fields(fields: &[(String, Option<String>)]) -> Vec<QueryField> {
    fields
        .iter()
        .map(|(name, label)| QueryField {
            field_name: name.clone(),
            table_alias: None,
            label: label.clone(),
        })
        .collect()
}

/// The Rust filter's row for `case`.
fn rust_filtered(case: &FieldsCase) -> Value {
    let mut row = case.row.clone();
    let denied: BTreeSet<&str> = case.denied.iter().map(String::as_str).collect();
    filter_gather_row(
        &mut row,
        &query_fields(&case.fields),
        &|name| !denied.contains(name),
        case.has_type,
    );
    row
}

/// No field the viewer may not read is in the filtered row: not in a nested
/// `fields` object (star or whole projection), and no `fields.x` projection of
/// a denied `x` under its key. Only for a row with a `type`, as the model.
fn leaked(case: &FieldsCase, out: &Value) -> Option<String> {
    if !case.has_type {
        return None;
    }
    let denied: BTreeSet<&str> = case.denied.iter().map(String::as_str).collect();
    let q = query_fields(&case.fields);
    let star = q.is_empty();
    let obj = out.as_object()?;
    let whole: Vec<String> = if star {
        vec!["fields".to_string()]
    } else {
        q.iter()
            .filter(|f| f.field_name == "fields")
            .map(|f| f.result_key().to_string())
            .collect()
    };
    for key in &whole {
        if let Some(inner) = obj.get(key).and_then(Value::as_object)
            && let Some(bad) = inner.keys().find(|k| denied.contains(k.as_str()))
        {
            return Some(format!("{bad} left in {key}"));
        }
    }
    if !star {
        for f in &q {
            if let Some(path) = f.field_name.strip_prefix("fields.") {
                let top = path.split('.').next().unwrap_or(path);
                if denied.contains(top) && obj.contains_key(f.result_key()) {
                    return Some(format!("{} kept though {top} is denied", f.result_key()));
                }
            }
        }
    }
    None
}

fn check_fields(oracle: &mut Oracle, case: &FieldsCase) -> Result<(), String> {
    let line = json!({
        "fields": case.fields.iter().map(|(n, l)| json!({"field_name": n, "label": l})).collect::<Vec<_>>(),
        "denied": case.denied,
        "has_type": case.has_type,
        "row": case.row,
    });
    let lean = oracle.ask(&line);
    let rust = rust_filtered(case);
    if lean != rust {
        return Err(format!(
            "the Rust field filter and the Lean model disagree\n  Rust: {rust}\n  Lean: {lean}\n  case: {line}"
        ));
    }
    if let Some(what) = leaked(case, &rust) {
        return Err(format!(
            "a restricted field escaped: {what}\n  case: {line}"
        ));
    }
    Ok(())
}

#[test]
fn the_rust_field_filter_and_the_lean_model_agree() {
    let Some(oracle) = Oracle::start("--fields") else {
        return;
    };
    let oracle = RefCell::new(oracle);
    let result = TestRunner::new(config()).run(&fields_case(), |case| {
        check_fields(&mut oracle.borrow_mut(), &case).map_err(TestCaseError::fail)
    });
    if let Err(e) = result {
        panic!("{e}");
    }
}

/// A fixed case for each shape: `item.*`, whole `fields` with a label,
/// an explicit nested path, and a row with no type.
#[test]
fn the_field_filter_agrees_on_each_shape() {
    let Some(mut oracle) = Oracle::start("--fields") else {
        return;
    };
    let nested = json!({"a": 1, "b": 2, "c": 3});
    let star = json!({"id": "i", "type": "page", "fields": nested});
    let whole = json!({"fields": nested, "id": "i", "type": "page", "status": 1,
        "author_id": "x", "stage_id": "y"});
    let explicit = json!({"a": 1, "b.sub": 2, "title": "t", "id": "i", "type": "page",
        "status": 1, "author_id": "x", "stage_id": "y"});
    let shapes = [
        (vec![], star.clone(), true),
        (vec![], star, false),
        (vec![("fields", None)], whole.clone(), true),
        (vec![("fields", Some("f"))], whole, true),
        (
            vec![("fields.a", None), ("fields.b.sub", None), ("title", None)],
            explicit,
            true,
        ),
    ];
    for (fields, row, has_type) in shapes {
        let case = FieldsCase {
            fields: fields
                .into_iter()
                .map(|(n, l)| (n.to_string(), l.map(str::to_string)))
                .collect(),
            denied: vec!["a".to_string(), "b".to_string()],
            has_type,
            row,
        };
        check_fields(&mut oracle, &case).unwrap_or_else(|e| panic!("{e}"));
    }
}

// ---------------------------------------------------------------------------
// Reconstruction
// ---------------------------------------------------------------------------

/// The field names a case's items carry and its plugins may declare.
const ACCESS_FIELD_NAMES: [&str; 4] = ["secret", "body", "audience", "venue"];

/// The item `access_item_from_row` rebuilds from the access columns of a
/// gather row, whatever the row's own fields are called and hold, is the full
/// item to the access check: the same item facts, and
/// every plugin is sent the same declared fields with the same values. The
/// row's `_access_fields` is built from the full item's fields as
/// `declared_fields_sql` selects them (the declared names for the item's type
/// the item has; null when it has none). The Rust side of the model's
/// `reconstruction_sound`.
#[test]
fn a_rebuilt_item_has_the_full_items_access_facts() {
    use std::collections::BTreeMap;
    use trovato_kernel::models::Item;
    use trovato_kernel::plugin::AccessDecl;
    let types = vec!["page", "article", "club"];
    let names = || prop::sample::subsequence(ACCESS_FIELD_NAMES.to_vec(), 0..=4);
    // What the gather's own fields put in the row under the names of item
    // columns: another item's values, text, a number, or nothing.
    let stand_in = prop_oneof![
        any::<u128>().prop_map(|n| json!(Uuid::from_u128(n))),
        prop::sample::select(types.clone()).prop_map(|t| json!(t)),
        any::<i16>().prop_map(|n| json!(n)),
        Just(Value::Null),
    ];
    let shadows = prop::collection::btree_map(
        prop::sample::select(vec![
            "id",
            "type",
            "status",
            "author_id",
            "stage_id",
            "kind",
            "fields",
        ]),
        stand_in,
        0..=7,
    );
    // Up to three plugins, each declaring fields for up to two types.
    let plugin = prop::collection::btree_map(prop::sample::select(types.clone()), names(), 0..=2);
    let item = (
        (
            any::<u128>(),
            prop::sample::select(types),
            any::<u128>(),
            any::<i16>(),
            any::<u128>(),
        ),
        prop::collection::btree_map(
            prop::sample::select(ACCESS_FIELD_NAMES.to_vec()),
            any::<u8>(),
            0..=4,
        ),
        prop::collection::vec(plugin, 0..=3),
        ".{0,12}",
        any::<i64>(),
        any::<i16>(),
        shadows,
    );
    TestRunner::new(config())
        .run(
            &item,
            |((id, ty, author, status, stage), fields, plugins, title, stamp, kind, shadows)| {
                let decls: Vec<AccessDecl> = plugins
                    .into_iter()
                    .map(|p| AccessDecl {
                        fields: p
                            .into_iter()
                            .map(|(t, n)| {
                                (t.to_string(), n.into_iter().map(str::to_string).collect())
                            })
                            .collect(),
                    })
                    .collect();
                let full = Item {
                    id: Uuid::from_u128(id),
                    current_revision_id: Some(Uuid::from_u128(id ^ 1)),
                    item_type: ty.to_string(),
                    title,
                    author_id: Uuid::from_u128(author),
                    status,
                    created: stamp,
                    changed: stamp,
                    promote: 1,
                    sticky: 1,
                    fields: fields
                        .iter()
                        .map(|(k, v)| (k.to_string(), json!(v)))
                        .collect(),
                    stage_id: Uuid::from_u128(stage),
                    language: "fr".to_string(),
                    item_group_id: Uuid::from_u128(id ^ 2),
                    retention_days: Some(7),
                    comment_mode: None,
                    kind,
                };
                // `_access_fields`: the full item's fields every plugin
                // declared for its type, as `declared_fields_sql` selects them.
                let declared: BTreeMap<String, Value> = decls
                    .iter()
                    .flat_map(|d| d.fields_for(ty).iter())
                    .filter_map(|n| full.fields.get(n).map(|v| (n.clone(), v.clone())))
                    .collect();
                let access = if declared.is_empty() {
                    Value::Null
                } else {
                    declared.into_iter().collect()
                };
                // The row `row_to_json` makes from the gather's own fields,
                // which may take any name of an item column and hold anything,
                // and then the kernel's columns.
                let mut row: serde_json::Map<String, Value> = shadows
                    .iter()
                    .map(|(name, stand_in)| (name.to_string(), stand_in.clone()))
                    .collect();
                for (reserved, own) in [
                    ("_access_id", json!(full.id)),
                    ("_access_type", json!(full.item_type)),
                    ("_access_status", json!(full.status)),
                    ("_access_author_id", json!(full.author_id)),
                    ("_access_stage_id", json!(full.stage_id)),
                    ("_access_kind", json!(full.kind)),
                    ("_access_fields", access),
                ] {
                    row.insert(reserved.to_string(), own);
                }
                let row = Value::Object(row);
                let rebuilt = rebuilt_item(&row).expect("the columns rebuild an item");
                prop_assert_eq!(rebuilt.id, full.id);
                prop_assert_eq!(&rebuilt.item_type, &full.item_type);
                prop_assert_eq!(rebuilt.author_id, full.author_id);
                prop_assert_eq!(rebuilt.status, full.status);
                prop_assert_eq!(rebuilt.is_published(), full.is_published());
                prop_assert_eq!(rebuilt.stage_id, full.stage_id);
                prop_assert_eq!(rebuilt.kind, full.kind);
                prop_assert_eq!(ItemFacts::of(&rebuilt), ItemFacts::of(&full));
                for decl in &decls {
                    prop_assert_eq!(
                        plugin_access_fields(decl, &rebuilt),
                        plugin_access_fields(decl, &full),
                        "a plugin is sent other fields about the rebuilt item"
                    );
                }
                Ok(())
            },
        )
        .expect("the rebuilt item reads as the full one");
}
