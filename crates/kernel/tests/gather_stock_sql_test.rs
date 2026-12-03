#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every stock gather definition keeps its SQL (B379a).
//!
//! Collects each gather definition seeded by a kernel or plugin migration and
//! each default view the kernel registers,
//! builds its row query and count query as an anonymous viewer and as no
//! viewer, and compares the text with `fixtures/stock_gather_sql.txt`, which
//! was generated from the builder as it was before relationship modes,
//! conditions and related-table filters existed. A change that alters the SQL
//! of an existing definition fails here. `UPDATE_GOLDEN=1` rewrites the file
//! (a deliberate, reviewed change only).
//!
//! No database needed.

use std::path::{Path, PathBuf};

use trovato_kernel::gather::{GatherQueryBuilder, QueryDefinition};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn migrations() -> Vec<PathBuf> {
    let root = repo_root();
    let mut dirs = vec![root.join("crates/kernel/migrations")];
    let mut plugins: Vec<_> = std::fs::read_dir(root.join("plugins"))
        .unwrap()
        .filter_map(|e| e.ok())
        .map(|e| e.path().join("migrations"))
        .filter(|p| p.is_dir())
        .collect();
    plugins.sort();
    dirs.extend(plugins);
    let mut files = Vec::new();
    for dir in dirs {
        let mut sql: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "sql"))
            .collect();
        sql.sort();
        files.extend(sql);
    }
    files
}

/// The single-quoted SQL string literals of `sql` that start with `{`.
fn json_literals(sql: &str) -> Vec<String> {
    let bytes: Vec<char> = sql.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        // Skip `--` comments so an apostrophe in one is not a quote.
        if bytes[i] == '-' && bytes.get(i + 1) == Some(&'-') {
            while i < bytes.len() && bytes[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if bytes[i] == '\'' {
            let mut lit = String::new();
            i += 1;
            while i < bytes.len() {
                if bytes[i] == '\'' {
                    if bytes.get(i + 1) == Some(&'\'') {
                        lit.push('\'');
                        i += 2;
                        continue;
                    }
                    break;
                }
                lit.push(bytes[i]);
                i += 1;
            }
            if lit.trim_start().starts_with('{') {
                out.push(lit);
            }
        }
        i += 1;
    }
    out
}

/// Definitions that exercise the builder's older paths (joins, groups,
/// sorts, tags, aggregation), beyond the few the migrations seed.
fn synthetic() -> Vec<serde_json::Value> {
    use serde_json::json;
    vec![
        json!({"base_table": "item", "item_type": "blog",
            "relationships": [
                {"name": "a", "target_table": "url_alias", "join_type": "left",
                 "local_field": "id", "foreign_field": "item_id"},
                {"name": "t", "target_table": "category_tag", "join_type": "inner",
                 "local_field": "id", "foreign_field": "id"}],
            "fields": [{"field_name": "alias", "table_alias": "a"}],
            "filters": [{"field": "title", "operator": "contains", "value": "a_b%"}],
            "sorts": [{"field": "created", "direction": "desc", "nulls": "last"}]}),
        json!({"base_table": "item",
            "filters": [{"field": "fields.city", "operator": "equals", "value": "Barga"},
                        {"field": "status", "operator": "in", "value": [1, 2]},
                        {"field": "changed", "operator": "greater_than", "value": 100}],
            "filter_groups": [{"conjunction": "or", "filters": [
                {"field": "title", "operator": "starts_with", "value": "x"},
                {"field": "promote", "operator": "equals", "value": 1}],
                "groups": [{"filters": [{"field": "sticky", "operator": "equals", "value": 0}]}]}],
            "sorts": [{"field": "fields.weight", "direction": "asc"},
                      {"field": "title", "direction": "desc"}]}),
        json!({"base_table": "item",
            "filters": [{"field": "fields.tags", "operator": "has_tag",
                         "value": "0193a5a0-0000-7000-8000-000000000042"},
                        {"field": "fields.body", "operator": "full_text_search", "value": "hello world"}]}),
        json!({"base_table": "comment", "stage_aware": false,
            "group_by": ["status"],
            "aggregates": [{"function": "count", "label": "n"}],
            "sorts": [{"field": "n", "direction": "desc"}]}),
        json!({"base_table": "item", "stage_aware": false, "item_type": "page",
            "filters": [{"field": "title", "operator": "is_not_null", "value": null}]}),
    ]
}
fn snapshot() -> String {
    let root = repo_root();
    let mut out = String::new();
    for (i, value) in synthetic().into_iter().enumerate() {
        out.push_str(&format!("== synthetic #{}\n", i + 1));
        let def: QueryDefinition = match serde_json::from_value(value) {
            Ok(def) => def,
            Err(e) => {
                out.push_str(&format!("UNPARSEABLE: {e}\n"));
                continue;
            }
        };
        let builder =
            GatherQueryBuilder::new(def, LIVE_STAGE_ID).with_viewer(Some(UserContext::anonymous()));
        out.push_str(&format!(
            "{}\n{}\n",
            builder.build(1, 20),
            builder.build_count()
        ));
    }
    for query in trovato_kernel::gather::GatherService::default_views() {
        out.push_str(&format!("== default view {}\n", query.query_id));
        for (label, viewer) in [
            ("anonymous", Some(UserContext::anonymous())),
            ("no viewer", None),
        ] {
            let builder = GatherQueryBuilder::new(query.definition.clone(), LIVE_STAGE_ID)
                .with_viewer(viewer);
            out.push_str(&format!("-- {label} rows\n{}\n", builder.build(1, 20)));
            out.push_str(&format!("-- {label} count\n{}\n", builder.build_count()));
        }
    }
    for file in migrations() {
        let sql = std::fs::read_to_string(&file).unwrap();
        let mut n = 0;
        for lit in json_literals(&sql) {
            let Ok(value) = serde_json::from_str::<serde_json::Value>(&lit) else {
                continue;
            };
            if value.get("base_table").is_none() {
                continue;
            }
            n += 1;
            let rel = file.strip_prefix(&root).unwrap().display();
            out.push_str(&format!("== {rel} #{n}\n"));
            let def: QueryDefinition = match serde_json::from_value(value) {
                Ok(def) => def,
                Err(e) => {
                    out.push_str(&format!("UNPARSEABLE: {e}\n"));
                    continue;
                }
            };
            for (label, viewer) in [
                ("anonymous", Some(UserContext::anonymous())),
                ("no viewer", None),
            ] {
                let builder =
                    GatherQueryBuilder::new(def.clone(), LIVE_STAGE_ID).with_viewer(viewer);
                out.push_str(&format!("-- {label} rows\n{}\n", builder.build(1, 20)));
                out.push_str(&format!("-- {label} count\n{}\n", builder.build_count()));
            }
        }
    }
    out
}

#[test]
fn every_stock_gather_keeps_its_sql() {
    let golden = repo_root().join("crates/kernel/tests/fixtures/stock_gather_sql.txt");
    let now = snapshot();
    assert!(
        now.contains("== default view core.published_items"),
        "the kernel's default views are missing from the snapshot"
    );
    assert!(
        now.matches("== ").count() >= 5,
        "found too few stock definitions: the migration scan is broken"
    );
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::write(&golden, &now).unwrap();
        return;
    }
    let before = std::fs::read_to_string(&golden).expect("golden file present");
    assert!(
        before == now,
        "stock gather SQL changed; first differing line: {:?}",
        before
            .lines()
            .zip(now.lines())
            .find(|(a, b)| a != b)
            .map(|(a, b)| format!("was {a:?}, now {b:?}"))
    );
}
