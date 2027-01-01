//! The shapes of `profile_gather_shapes_test` and `profile_gather_joins_test`, and how
//! they are run. Included with `#[path]` by both.

#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::gather::{QueryContext, QueryDefinition};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use trovato_kernel_test_common::{TestApp, defer_cleanup, run_test, shared_app};
use uuid::Uuid;

/// One gather, where it belongs in the lists, and what a visitor sends with it.
pub struct Shape {
    /// The place that reads the field: every place is seen to read one.
    pub place: &'static str,
    /// What the shapes that tell are counted by.
    pub group: String,
    label: String,
    definition: Value,
    exposed: Value,
    args: Vec<(String, String)>,
    /// Whether it may be refused: a column that a comparison cannot read.
    may_fail: bool,
    /// For a shape that reaches another item, which no gather lets be a profile,
    /// the way it does: seen to read a field of a page instead.
    reaches: Option<String>,
}

/// The kinds a gather can name.
fn kinds() -> [Value; 5] {
    [
        json!([]),
        json!(["profile"]),
        json!(["translation"]),
        json!(["content", "profile"]),
        json!(["content", "profile", "translation"]),
    ]
}

/// Every operator that compares, with a value one of the hidden ones meets.
const COMPARISONS: [(&str, &str); 13] = [
    ("equals", "aaa"),
    ("not_equals", "aaa"),
    ("contains", "aa"),
    ("starts_with", "a"),
    ("ends_with", "a"),
    ("greater_than", "mmm"),
    ("less_than", "mmm"),
    ("greater_or_equal", "mmm"),
    ("less_or_equal", "mmm"),
    ("in", "aaa"),
    ("not_in", "aaa"),
    ("is_null", ""),
    ("is_not_null", ""),
];

/// Every operator that does not, each reading a field whether or not the
/// name starts with `fields.`.
fn others() -> [Value; 7] {
    [
        json!("has_tag"),
        json!("has_any_tag"),
        json!("has_all_tags"),
        json!("has_tag_or_descendants"),
        json!("full_text_search"),
        json!({ "custom": "jsonb_array_contains" }),
        json!({ "custom": "no_such_filter" }),
    ]
}

/// The filters to put in every place: a name, whether it may fail, the
/// operator and the value.
fn filters(tag: Uuid) -> Vec<(bool, Value)> {
    let mut all = Vec::new();
    for (operator, value) in COMPARISONS {
        let value = match operator {
            "in" | "not_in" => json!([value]),
            "is_null" | "is_not_null" => Value::Null,
            _ => json!(value),
        };
        for (field, may_fail) in [
            ("fields.digest_frequency", false),
            ("fields.deep.er", false),
            // Columns that hold what the fields do.
            ("fields", true),
            ("search_vector", true),
            ("filter_values", true),
        ] {
            all.push((
                may_fail,
                json!({ "field": field, "operator": operator, "value": value }),
            ));
        }
    }
    for operator in others() {
        // `language`, `title` and `type` are columns too, which such an
        // operator does not read.
        for field in ["language", "title", "type", "topics"] {
            for field in [field.to_string(), format!("fields.{field}")] {
                let value = if operator == "full_text_search" {
                    json!("aaa")
                } else if operator == "has_any_tag" || operator == "has_all_tags" {
                    json!([tag])
                } else {
                    json!(tag)
                };
                all.push((
                    false,
                    json!({ "field": field, "operator": operator, "value": value }),
                ));
            }
        }
    }
    all
}

/// A field's, a tag's and a column's name: each is tried under every kind.
const COMMON: [&str; 4] = [
    "fields.digest_frequency",
    "language",
    "topics",
    "fields.topics",
];

/// A gather with one filter that reads a field, in every place there is.
pub fn filtered(tag: Uuid, shapes: &mut Vec<Shape>) {
    for (i, kinds) in kinds().into_iter().enumerate() {
        for (may_fail, filter) in filters(tag) {
            // Those under every kind, and every name under the widest listing.
            let name = filter["field"].as_str().unwrap();
            if i < 4 && !COMMON.contains(&name) {
                continue;
            }
            let mut add = |place, definition: Value, exposed: Value, args| {
                shapes.push(Shape {
                    place,
                    group: format!("{place}, {} {}", filter["field"], filter["operator"]),
                    label: format!("{definition} {exposed}"),
                    definition,
                    exposed,
                    args,
                    may_fail,
                    reaches: None,
                });
            };
            let base = json!({ "base_table": "item", "kinds": kinds });
            let mut fixed = base.clone();
            fixed["filters"] = json!([filter]);
            add("fixed", fixed, json!({}), vec![]);
            if may_fail {
                continue;
            }
            let mut grouped = base.clone();
            grouped["filter_groups"] = json!([{ "conjunction": "or", "filters": [filter,
                { "field": "title", "operator": "equals", "value": "nobody's" }] }]);
            add("grouped", grouped, json!({}), vec![]);
            let value = &filter["value"];
            if value.is_null() {
                continue;
            }
            let mut asked = base.clone();
            let mut open = filter.clone();
            open["exposed"] = json!(true);
            open["value"] = Value::Null;
            asked["filters"] = json!([open]);
            let name = filter["field"].as_str().unwrap();
            add("exposed", asked, json!({ name: value }), vec![]);
            if let Some(text) = value.as_str() {
                let mut argued = base.clone();
                let mut from_url = filter.clone();
                from_url["value"] = json!({ "url_arg": "d" });
                argued["filters"] = json!([from_url]);
                let args = vec![("d".to_string(), text.to_string())];
                add("url argument", argued, json!({}), args);
            }
        }
    }
}

/// A gather ordered by a field, under every name that reads one.
pub fn sorted(shapes: &mut Vec<Shape>) {
    for kinds in kinds() {
        for field in [
            "fields.digest_frequency",
            "fields.language",
            "fields.deep.er",
            "fields",
            "filter_values",
            "search_vector",
            "language",
            "title",
        ] {
            for (direction, nulls) in [
                ("asc", Value::Null),
                ("desc", Value::Null),
                ("asc", json!("first")),
            ] {
                let mut sort = json!({ "field": field, "direction": direction });
                if !nulls.is_null() {
                    sort["nulls"] = nulls;
                }
                let definition = json!({ "base_table": "item", "kinds": kinds, "sorts": [sort] });
                shapes.push(Shape {
                    place: "sort",
                    group: format!("sort by {field}"),
                    label: format!("{definition}"),
                    definition,
                    exposed: json!({}),
                    args: vec![],
                    may_fail: false,
                    reaches: None,
                });
            }
        }
    }
}

/// The names a relationship is given: plain ones, and those the statements of a
/// gather use or used for tables of their own.
const NAMES: [&str; 10] = [
    "p",
    "original",
    "the_original",
    "_c",
    "_a",
    "_n",
    "td",
    "g",
    "account",
    "users",
];

/// A gather that reaches another item in every way there is, with the field
/// read as a condition, a filter, a sort or a column, or as what is joined on.
pub fn related(tag: Uuid, shapes: &mut Vec<Shape>) {
    for (i, kinds) in kinds().into_iter().enumerate() {
        let base = json!({ "base_table": "item", "kinds": kinds });
        for (n, name) in NAMES.into_iter().enumerate() {
            // Every kind under a plain name, the widest listing under all.
            if n > 0 && i < 4 {
                continue;
            }
            for (at, on) in [
                ("item", "author_id", "author_id"),
                ("item_translation", "id", "item_id"),
                ("item", "tenant_id", "tenant_id"),
                ("item", "id", "host_id"),
                ("item_translation", "tenant_id", "tenant_id"),
                // Columns that hold what the fields do, on both sides.
                ("item", "fields", "fields"),
                ("item", "filter_values", "filter_values"),
                ("item", "search_vector", "search_vector"),
                ("item_translation", "fields", "fields"),
            ]
            .into_iter()
            .enumerate()
            {
                // What a name stands in for does not depend on the columns that
                // are joined: each table once under the later names.
                if n > 1 && at > 1 {
                    continue;
                }
                reach(tag, &base, "", name, on, shapes);
            }
        }
    }
}

/// The category of a test whose tag is `tag`.
fn category_of(tag: Uuid) -> String {
    format!("shapes_{}", &tag.simple().to_string()[8..])
}

/// A gather of records, the terms of a category, that reaches an item.
pub fn recorded(tag: Uuid, shapes: &mut Vec<Shape>) {
    let base = json!({ "record_type": "category_term", "filters": [
        { "field": "category", "operator": "equals", "value": category_of(tag) }] });
    for name in NAMES {
        for target in ["item", "item_translation"] {
            let on = (target, "tenant_id", "tenant_id");
            reach(tag, &base, "records, ", name, on, shapes);
        }
    }
}

/// The gathers over `base` that reach the table of `on` by its two columns.
fn reach(
    tag: Uuid,
    base: &Value,
    from: &str,
    name: &str,
    on: (&str, &str, &str),
    shapes: &mut Vec<Shape>,
) {
    let (target, local, foreign) = on;
    // Joined on what the fields are: the join itself reads them.
    let by_fields = !foreign.ends_with("id");
    let reads = [
        json!({ "field": "fields.digest_frequency", "operator": "equals", "value": "aaa" }),
        json!({ "field": "language", "operator": "has_tag", "value": tag }),
    ];
    let filtered = |definition: &Value, filter: Value| {
        let mut filters = definition["filters"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        filters.push(filter);
        let mut definition = definition.clone();
        definition["filters"] = json!(filters);
        definition
    };
    for mode in ["inner", "left", "right", "exists", "not_exists", "nested"] {
        for read in &reads {
            let mut to = json!({ "name": name, "target_table": target,
                "local_field": local, "foreign_field": foreign });
            let semi = matches!(mode, "exists" | "not_exists" | "nested");
            if semi {
                to["mode"] = json!("exists");
            } else {
                to["join_type"] = json!(mode);
            }
            let mut definition = base.clone();
            match mode {
                "not_exists" => {
                    let none = json!({ "field": name, "operator": "not_exists", "value": null });
                    definition = filtered(&definition, none);
                    definition["relationships"] = json!([to]);
                }
                "nested" => {
                    to["local_table"] = json!("outer_one");
                    definition["relationships"] = json!([
                        { "name": "outer_one", "target_table": "item", "mode": "exists",
                          "local_field": "tenant_id", "foreign_field": "tenant_id" },
                        to]);
                }
                _ => definition["relationships"] = json!([to]),
            }
            let mut add = |what: &str, definition: Value| {
                shapes.push(Shape {
                    place: "relationship",
                    group: format!("{from}{mode} {target} on {local} as {name}"),
                    label: format!("{what}: {definition}"),
                    definition,
                    exposed: json!({}),
                    args: vec![],
                    // A condition compares columns alone, and not every column
                    // can be compared.
                    may_fail: read["operator"] != "equals" || by_fields,
                    reaches: Some(format!("{from}{mode}, {what}")),
                });
            };
            if by_fields && read["operator"] == "equals" {
                add("joined on it", definition.clone());
            }
            let last = definition["relationships"].as_array().unwrap().len() - 1;
            let mut conditioned = definition.clone();
            conditioned["relationships"][last]["conditions"] = json!([read]);
            add("condition", conditioned);
            if semi || read["operator"] != "equals" {
                continue;
            }
            let mut filter = read.clone();
            filter["table_alias"] = json!(name);
            add("filter", filtered(&definition, filter));
            let mut by = definition.clone();
            by["sorts"] = json!([{ "field": "fields.digest_frequency",
                "table_alias": name, "direction": "asc" }]);
            if !from.is_empty() {
                // One record has a row for each item it reaches: they are told
                // apart by the item, which also orders those of one value.
                let key = if target == "item" { "id" } else { "item_id" };
                by["fields"] = json!([{ "field_name": "id" },
                    { "field_name": key, "table_alias": name, "label": "beside" }]);
                let next = json!({ "field": key, "table_alias": name, "direction": "asc" });
                by["sorts"].as_array_mut().unwrap().push(next);
            }
            add("sort", by);
            if target != "item" {
                continue;
            }
            let mut shown = definition.clone();
            shown["fields"] = json!([{ "field_name": "id" },
                { "field_name": "id", "table_alias": name, "label": "beside" },
                { "field_name": "fields.digest_frequency", "table_alias": name,
                  "label": "theirs" }]);
            // Rows of one item are in no order of their own.
            shown["sorts"] = json!([{ "field": "id", "direction": "asc" },
                { "field": "id", "table_alias": name, "direction": "asc" }]);
            add("columns", shown);
            // Read where the count and the last comment are worked out.
            for column in ["comment_count", "last_activity"] {
                let mut by = definition.clone();
                by["sorts"] = json!([{ "field": column, "table_alias": name,
                    "direction": "asc" }]);
                add(column, by);
            }
        }
    }
}

/// The places of [`included`].
pub const INCLUDED: [&str; 4] = [
    "included filter",
    "included order",
    "included by its field",
    "including by its field",
];

/// A gather with another in it: the field read by a filter or the order of the
/// inner one, or by what the two are matched on, on either side.
pub fn included(tag: Uuid, shapes: &mut Vec<Shape>) {
    let hidden = "fields.digest_frequency";
    let content = json!({ "base_table": "item" });
    for kinds in kinds() {
        let listing = json!({ "base_table": "item", "kinds": kinds });
        let mut add = |place, outer: &Value, inner: Value, on: (&str, &str), singular: bool| {
            let by_id = json!([{ "field": "id", "direction": "asc" }]);
            let mut definition = outer.clone();
            definition["sorts"] = by_id.clone();
            definition["includes"] = json!({ "within": { "definition": inner,
                "parent_field": on.0, "child_field": on.1, "singular": singular } });
            // And one level further in.
            let mut deeper = content.clone();
            deeper["sorts"] = by_id;
            deeper["includes"] = json!({ "outer": { "definition": definition,
                "parent_field": "author_id", "child_field": "author_id" } });
            for definition in [definition, deeper] {
                shapes.push(Shape {
                    place,
                    group: format!("{place}, one alone: {singular}"),
                    label: definition.to_string(),
                    definition,
                    exposed: json!({}),
                    args: vec![],
                    may_fail: false,
                    reaches: None,
                });
            }
        };
        for singular in [false, true] {
            for read in [
                json!({ "field": hidden, "operator": "equals", "value": "aaa" }),
                json!({ "field": "language", "operator": "has_tag", "value": tag }),
            ] {
                let mut inner = listing.clone();
                inner["filters"] = json!([read]);
                let by = ("author_id", "author_id");
                add(INCLUDED[0], &content, inner, by, singular);
            }
            for direction in ["asc", "desc"] {
                let mut inner = listing.clone();
                inner["sorts"] = json!([{ "field": hidden, "direction": direction }]);
                add(
                    INCLUDED[1],
                    &content,
                    inner,
                    ("stage_id", "stage_id"),
                    singular,
                );
            }
            let by = ("title", hidden);
            add(INCLUDED[2], &content, listing.clone(), by, singular);
            let by = (hidden, "title");
            add(INCLUDED[3], &listing, content.clone(), by, singular);
        }
    }
}

/// A filter that a plugin ranks the items for. No test has the service that turns
/// its words into a vector, so none ranks an item here: it is refused, or lists
/// nothing, and says no more of a field it names.
pub fn ranked(_: Uuid, shapes: &mut Vec<Shape>) {
    for kinds in kinds() {
        for operator in [
            json!("semantic_similarity"),
            json!({ "ranked": "trovato_semantic" }),
        ] {
            for field in [
                "fields.digest_frequency",
                "digest_frequency",
                "fields",
                "id",
            ] {
                let filter = json!({ "field": field, "operator": operator, "value": "aaa" });
                let base = json!({ "base_table": "item", "kinds": kinds });
                let mut fixed = base.clone();
                fixed["filters"] = json!([filter]);
                let mut asked = base.clone();
                asked["filters"] = json!([{ "field": field, "operator": operator,
                    "value": null, "exposed": true }]);
                let mut grouped = base.clone();
                grouped["filter_groups"] = json!([{ "conjunction": "or", "filters": [filter,
                    { "field": "title", "operator": "equals", "value": "First" }] }]);
                let mut conditioned = base.clone();
                conditioned["relationships"] = json!([{ "name": "p", "target_table": "item",
                    "local_field": "author_id", "foreign_field": "author_id",
                    "conditions": [filter] }]);
                let mut inner = json!({ "base_table": "item" });
                inner["includes"] = json!({ "within": { "definition": fixed,
                    "parent_field": "author_id", "child_field": "author_id" } });
                for (place, definition, exposed) in [
                    ("fixed", fixed, json!({})),
                    ("exposed", asked, json!({ field: "aaa" })),
                    ("grouped", grouped, json!({})),
                    ("condition", conditioned, json!({})),
                    ("included", inner, json!({})),
                ] {
                    shapes.push(Shape {
                        place: "ranked",
                        group: format!("ranked by {operator}, {place}"),
                        label: definition.to_string(),
                        definition,
                        exposed,
                        args: vec![],
                        may_fail: true,
                        reaches: None,
                    });
                }
            }
        }
    }
}

/// What `viewer` gets of `shape`: the rows in order and the total, or that it
/// was refused.
async fn answer(app: &TestApp, shape: &Shape, viewer: &UserContext) -> Result<Value, String> {
    let definition: QueryDefinition = serde_json::from_value(shape.definition.clone())
        .unwrap_or_else(|e| panic!("{}: {e}", shape.label));
    let context = QueryContext {
        current_user_id: Some(viewer.id),
        viewer: Some(viewer.clone()),
        url_args: shape.args.iter().cloned().collect(),
        ..Default::default()
    };
    let result = app
        .state
        .gather()
        .execute_definition(
            &definition,
            &serde_json::from_value(json!({ "items_per_page": 50 })).unwrap(),
            1,
            serde_json::from_value(shape.exposed.clone()).unwrap(),
            LIVE_STAGE_ID,
            &context,
        )
        .await
        .map_err(|e| {
            let said = format!("{e:#}");
            // No answer to compare: the machine is too busy, whatever the field holds.
            assert!(!said.contains("pool timed out"), "{said}");
            said
        })?;
    Ok(json!({ "rows": result.items, "total": result.total }))
}

/// Whether `shape` is one of those by which it is seen that a place reads a field: over
/// every kind or within another gather, with a filter on one of the [`COMMON`] names or
/// none. No relationship reaches a profile, for anybody: see [`seen_to_read`].
fn shows(shape: &Shape) -> bool {
    let given = &shape.definition;
    let every_kind = given["kinds"]
        .as_array()
        .is_none_or(|kinds| kinds.len() == 3);
    let filter = [
        &given["filters"][0],
        &given["filter_groups"][0]["filters"][0],
    ];
    let named = filter.iter().find_map(|filter| filter["field"].as_str());
    shape.reaches.is_none() && every_kind && named.is_none_or(|name| COMMON.contains(&name))
}

/// The [`answer`] of each of `shapes` to a reader of profiles, and to who
/// administers accounts, for those that show that the shapes do read the fields
/// ([`shows`]).
async fn answers(
    app: &TestApp,
    shapes: &[Shape],
    places: &[&str],
    reader: &UserContext,
    manager: &UserContext,
) -> Vec<(Result<Value, String>, Option<Value>)> {
    let mut all = Vec::new();
    for shape in shapes {
        let read = answer(app, shape, reader).await;
        let control = match places.contains(&shape.place) && shows(shape) {
            true => answer(app, shape, manager).await.ok(),
            false => None,
        };
        all.push((read, control));
    }
    all
}

/// The options `viewer` is offered of a filter on each field, drawn from the
/// items of every kind.
async fn options(app: &TestApp, viewer: &UserContext) -> Vec<(String, Value)> {
    let gather = app.state.gather();
    let mut all = Vec::new();
    for kinds in kinds() {
        for item_type in [None, Some("profile"), Some("translation"), Some("page")] {
            let mut definition = json!({ "base_table": "item", "kinds": kinds });
            if let Some(name) = item_type {
                definition["item_type"] = json!(name);
            }
            let definition: QueryDefinition = serde_json::from_value(definition).unwrap();
            let access = gather
                .facet_access(&definition, viewer, &[LIVE_STAGE_ID])
                .await
                .unwrap();
            let of = item_type.unwrap_or("");
            for field in ["fields.digest_frequency", "digest_frequency"] {
                let values = gather
                    .fetch_distinct_values(field, of, &access)
                    .await
                    .unwrap();
                all.push((format!("{kinds} {of} {field}"), json!(values.values)));
            }
            for field in ["fields.topics", "topics", "fields.language", "language"] {
                let tags = gather
                    .fetch_faceted_reachable_tag_ids(
                        field,
                        of,
                        &[],
                        field,
                        &Default::default(),
                        &access,
                    )
                    .await
                    .unwrap();
                let tags: BTreeSet<Uuid> = tags.into_iter().collect();
                all.push((format!("{kinds} {of} tags of {field}"), json!(tags)));
            }
        }
    }
    all
}

/// `fut` on the host of site `tenant`.
async fn on<F: std::future::Future>(tenant: Uuid, fut: F) -> F::Output {
    let scope = trovato_kernel::tenant_scope::Scope {
        tenant,
        network_host: false,
    };
    trovato_kernel::tenant_scope::scope(scope, Box::pin(fut)).await
}

/// A site with an account of its own as the owner, gone when the test ends.
async fn site(app: &TestApp, prefix: &str) -> (Uuid, Uuid) {
    let machine = format!("{prefix}-{}", &Uuid::now_v7().simple().to_string()[16..]);
    let made = trovato_kernel::services::tenant_service::create_site_with_new_owner(
        &app.db,
        prefix,
        &machine,
        "owner",
        &format!("owner-{machine}@example.com"),
        Some("profile-shapes.invalid"),
        None,
        None,
    )
    .await
    .expect("make a site");
    let (db, tenant) = (app.db.clone(), made.tenant.id);
    defer_cleanup(move || async move {
        for sql in trovato_kernel_test_common::own_site::SITE_ROWS {
            let _ = sqlx::query(*sql).bind(tenant).execute(&db).await;
        }
    });
    (made.tenant.id, made.owner_id)
}

/// A site with two people, a page by each, their profiles and a translation of
/// each: the site, the profile and translation whose
/// fields change, and the page of the same person with its translation.
async fn world(app: &TestApp, prefix: &str) -> (Uuid, Vec<Uuid>, Vec<Uuid>) {
    let (tenant, one) = site(app, prefix).await;
    let two = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO users (id, name, pass, mail, status, tenant_id) \
         VALUES ($1, $1::text, '', '', 1, $2)",
    )
    .bind(two)
    .bind(tenant)
    .execute(&app.db)
    .await
    .unwrap();
    sqlx::query("SELECT create_profiles(ARRAY[$1::uuid])")
        .bind(two)
        .execute(&app.db)
        .await
        .unwrap();
    let (mut changing, mut pages) = (Vec::new(), Vec::new());
    for (account, title) in [(one, "First"), (two, "Second")] {
        let page = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, tenant_id) \
             VALUES ($1, 'page', $2, $3, 1, 1, 1, $4)",
        )
        .bind(page)
        .bind(title)
        .bind(account)
        .bind(tenant)
        .execute(&app.db)
        .await
        .unwrap();
        let profile: Uuid =
            sqlx::query_scalar("SELECT id FROM item WHERE author_id = $1 AND kind = 4")
                .bind(account)
                .fetch_one(&app.db)
                .await
                .unwrap();
        let fields = json!({ "digest_frequency": "mmm", "deep": { "er": "mmm" } });
        let words = trovato_kernel_test_common::translate(
            &app.db,
            profile,
            "it",
            "Profilo",
            fields.clone(),
        )
        .await;
        hide(&app.db, &[profile, words], &fields).await;
        let said =
            trovato_kernel_test_common::translate(&app.db, page, "it", title, fields.clone()).await;
        if account == one {
            changing = vec![profile, words];
            pages = vec![page, said];
        }
    }
    (tenant, changing, pages)
}

/// That the shapes that reach another item do read its fields, though it is never
/// a profile: each way there is among `shapes` gives `viewer` another answer once
/// the fields of a page they may read, and of its translation, are others.
async fn seen_to_read(
    app: &TestApp,
    shapes: &[Shape],
    pages: &[Uuid],
    states: &[Value],
    viewer: &UserContext,
) {
    // Listings of content under a plain name, and of records.
    let asked: Vec<&Shape> = shapes
        .iter()
        .filter(|s| s.reaches.is_some() && s.group.ends_with(" as p"))
        .filter(|s| s.definition["kinds"].as_array().is_none_or(Vec::is_empty))
        .collect();
    let mut given = Vec::new();
    for state in &states[..2] {
        hide(&app.db, pages, state).await;
        let mut answers = Vec::new();
        for shape in &asked {
            answers.push(answer(app, shape, viewer).await.ok());
        }
        given.push(answers);
    }
    let mut ways: BTreeMap<&str, bool> = BTreeMap::new();
    for (i, shape) in asked.iter().enumerate() {
        let way = shape.reaches.as_deref().unwrap();
        // Neither of these is a field.
        if way.ends_with("comment_count") || way.ends_with("last_activity") {
            continue;
        }
        *ways.entry(way).or_default() |= given[0][i].is_some() && given[0][i] != given[1][i];
    }
    let blind: Vec<_> = ways.iter().filter(|(_, read)| !**read).collect();
    assert!(blind.is_empty(), "no shape reads a field here: {blind:?}");
}

/// Give the profiles of the site `tenant` a private field of each name the shapes read
/// that they do not have as made: what is under no field is nobody's to see, so that
/// no shape would be seen to read it. Written as an import of long ago may have: a form
/// has no field called `title`.
async fn with_every_name(app: &TestApp, tenant: Uuid) {
    let types = app.state.content_types();
    on(
        tenant,
        types.add_field("profile", "topics", "Topics", "text"),
    )
    .await
    .unwrap();
    let more: Vec<Value> = ["deep", "language", "title", "type"]
        .map(|name| {
            json!({ "field_name": name, "field_type": "TextLong", "label": name,
                    "required": false, "cardinality": 1, "settings": {} })
        })
        .to_vec();
    sqlx::query(
        "UPDATE site_item_type \
         SET settings = jsonb_set(settings, '{fields}', settings->'fields' || $2) \
         WHERE tenant_id = $1 AND type = 'profile'",
    )
    .bind(tenant)
    .bind(Value::Array(more))
    .execute(&app.db)
    .await
    .unwrap();
    on(tenant, types.reload_site(tenant)).await.unwrap();
}

async fn hide(db: &PgPool, items: &[Uuid], fields: &Value) {
    sqlx::query("UPDATE item SET fields = $2 WHERE id = ANY($1)")
        .bind(items)
        .bind(fields)
        .execute(db)
        .await
        .unwrap();
}

/// Run the shapes `make` lists with other values in the hidden fields, and the
/// options of a filter with them: nothing may differ for a reader of profiles.
/// In each of `places` some shape does differ for who is shown the fields.
pub fn say_nothing(make: fn(Uuid, &mut Vec<Shape>), places: &'static [&'static str]) {
    run_test(async move {
        let app = shared_app().await;
        let (tenant, changing, pages) = world(app, "bg11p14s").await;
        with_every_name(app, tenant).await;
        let (tag, other) = (Uuid::now_v7(), Uuid::now_v7());
        // Before and after the other person's in every order, and none.
        let states = [
            json!({ "digest_frequency": "aaa", "deep": { "er": "aaa" }, "topics": [tag],
                "language": [tag], "title": [tag], "type": [tag] }),
            json!({ "digest_frequency": "zzz", "deep": { "er": "zzz" }, "topics": [other],
                "language": [other], "title": [other], "type": [other] }),
            json!({}),
        ];
        let (db, category) = (app.db.clone(), category_of(tag));
        sqlx::query(
            "INSERT INTO category (id, label, hierarchy, tenant_id) VALUES ($1, 'Shapes', 0, $2)",
        )
        .bind(&category)
        .bind(tenant)
        .execute(&db)
        .await
        .unwrap();
        let mut one =
            trovato_kernel_test_common::tags::SeedTag::new(Uuid::now_v7(), &category, "One");
        (one.created, one.tenant) = (1, tenant);
        let one_id = one.id;
        trovato_kernel_test_common::tags::insert_tag(&db, one).await;
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(one_id)
                .execute(&db)
                .await;
            let _ = sqlx::query("DELETE FROM category WHERE id = $1")
                .bind(category)
                .execute(&db)
                .await;
        });
        // What the first of them would be matched with, by its title or its fields.
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, tenant_id, \
             fields) SELECT $1, type, 'aaa', author_id, 1, 1, 1, tenant_id, $3 \
             FROM item WHERE id = $2",
        )
        .bind(Uuid::now_v7())
        .bind(pages[0])
        .bind(&states[0])
        .execute(&app.db)
        .await
        .unwrap();
        let viewer = |more: &[&str]| {
            let mut held = vec!["access content", "access user profiles"];
            held.extend(more);
            UserContext::authenticated(
                Uuid::now_v7(),
                held.iter().map(|p| (*p).to_string()).collect(),
            )
        };
        let (reader, manager) = (viewer(&[]), viewer(&["administer users"]));
        let mut shapes = Vec::new();
        make(tag, &mut shapes);

        let mut seen: Vec<Vec<Result<Value, String>>> = Vec::new();
        let mut offered = Vec::new();
        let mut managed: Vec<Vec<Option<Value>>> = Vec::new();
        let mut managed_offers = Vec::new();
        for state in &states {
            hide(&app.db, &changing, state).await;
            // The options are kept for a while, and a kept one tells nothing.
            app.state.gather().refresh_local().await.unwrap();
            on(tenant, async {
                // Two at a time: there are thousands, and beside the other tests more
                // of them wait for a connection until they give up.
                let part = |n: usize| {
                    let size = shapes.len().div_ceil(2);
                    let shapes = &shapes[(n * size).min(shapes.len())..];
                    answers(
                        app,
                        &shapes[..size.min(shapes.len())],
                        places,
                        &reader,
                        &manager,
                    )
                };
                let (a, b) = tokio::join!(part(0), part(1));
                let (answers, controls) = [a, b].into_iter().flatten().unzip();
                seen.push(answers);
                managed.push(controls);
                offered.push(options(app, &reader).await);
                managed_offers.push(options(app, &manager).await);
            })
            .await;
        }

        // By place, so that one hole does not hide another.
        let mut told: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (i, shape) in shapes.iter().enumerate() {
            if let Err(e) = &seen[0][i]
                && !shape.may_fail
            {
                let what = format!("{}: {e}", shape.label);
                told.entry(format!("refused, {}", shape.group))
                    .or_default()
                    .push(what);
            }
            let same = |a: &Result<Value, String>, b: &Result<Value, String>| match (a, b) {
                (Ok(a), Ok(b)) => a == b,
                (Err(_), Err(_)) => true,
                _ => false,
            };
            if !same(&seen[0][i], &seen[1][i]) || !same(&seen[0][i], &seen[2][i]) {
                let answered = |n: usize| match &seen[n][i] {
                    Ok(answer) => format!(
                        "{} rows, total {}",
                        answer["rows"].as_array().map_or(0, Vec::len),
                        answer["total"]
                    ),
                    Err(e) => e.clone(),
                };
                let what = format!(
                    "[{} | {} | {}] {}",
                    answered(0),
                    answered(1),
                    answered(2),
                    shape.label
                );
                told.entry(shape.group.clone()).or_default().push(what);
            }
        }
        for now in &offered[1..] {
            for ((what, before), (_, after)) in offered[0].iter().zip(now) {
                if before != after {
                    let what = format!("{what}: {before} then {after}");
                    told.entry("options".to_string()).or_default().push(what);
                }
            }
        }
        assert!(
            told.is_empty(),
            "of {} shapes these tell (one translation less may be a machine too busy: it is \
             left out where no connection came in time to decide it):\n{}",
            shapes.len(),
            told.iter()
                .map(|(group, which)| {
                    let first: String = which[0].chars().take(700).collect();
                    format!("{group}: {}, such as {first}", which.len())
                })
                .collect::<Vec<_>>()
                .join("\n")
        );

        // The shapes do read the fields: who is shown them gets other answers.
        for &place in places {
            let differ = shapes.iter().enumerate().any(|(i, shape)| {
                shape.place == place
                    && managed[0][i].is_some()
                    && managed[0][i] != managed[1][i]
                    && managed[0][i] != managed[2][i]
            });
            assert!(differ, "{place}: no shape reads a field");
        }
        for operator in others().iter().filter(|_| places.contains(&"fixed")) {
            // A profile has no search text, and nobody answers the last.
            if operator == "full_text_search" || operator["custom"] == "no_such_filter" {
                continue;
            }
            let differ = shapes.iter().enumerate().any(|(i, shape)| {
                shape.definition["filters"][0]["operator"] == *operator
                    && managed[0][i].is_some()
                    && managed[0][i] != managed[2][i]
            });
            assert!(differ, "{operator}: no shape reads a field");
        }
        assert_ne!(managed_offers[0], managed_offers[1], "the options");
        let seen = seen_to_read(app, &shapes, &pages, &states, &manager);
        on(tenant, seen).await;
    });
}

/// Who a field of the site's profiles is shown to, in [`say_to_whom_it_is_shown`].
const VISIBILITIES: [&str; 3] = ["public", "members", "private"];

/// `shape` over the fields of `visibility` in place of the two it names; `None` when it
/// reads another, or by an operator nobody can say the field of.
fn over(shape: &Shape, visibility: &str) -> Option<Shape> {
    let text = shape.definition.to_string();
    let named = ["digest_frequency", "topics"]
        .iter()
        .any(|name| text.contains(&format!("\"fields.{name}\"")));
    if !named || shape.may_fail || text.contains("custom") || text.contains("full_text_search") {
        return None;
    }
    let renamed = |given: &str| {
        given
            .replace("digest_frequency", &format!("{visibility}_text"))
            .replace("topics", &format!("{visibility}_tags"))
    };
    Some(Shape {
        place: shape.place,
        group: format!("{visibility}: {}", renamed(&shape.group)),
        label: renamed(&shape.label),
        definition: serde_json::from_str(&renamed(&text)).unwrap(),
        exposed: serde_json::from_str(&renamed(&shape.exposed.to_string())).unwrap(),
        args: shape.args.clone(),
        may_fail: false,
        reaches: None,
    })
}

/// Which rows an answer has, in order and with those within them, and the total.
fn listed(answer: &Result<Value, String>) -> Value {
    fn row(of: &Value) -> Value {
        match of {
            Value::Array(rows) => rows.iter().map(row).collect(),
            Value::Object(_) => json!([of["id"], row(&of["within"]), row(&of["outer"])]),
            _ => Value::Null,
        }
    }
    let answer = answer.as_ref().unwrap_or_else(|e| panic!("refused: {e}"));
    json!([row(&answer["rows"]), answer["total"]])
}

/// Run the shapes `make` lists over a public, a members' and a private field of a site's
/// profiles, as each sort of viewer. Who is shown a field is listed what an administrator
/// of accounts is; to anybody else no value of it makes a difference, though another
/// field of the same profile is open to them.
pub fn say_to_whom_it_is_shown(make: fn(Uuid, &mut Vec<Shape>)) {
    run_test(async move {
        let app = shared_app().await;
        let (tenant, changing, _) = world(app, "bg11p14o").await;
        let types = app.state.content_types();
        for visibility in VISIBILITIES {
            for name in ["text", "tags"] {
                let name = format!("{visibility}_{name}");
                on(tenant, types.add_field("profile", &name, &name, "text"))
                    .await
                    .unwrap();
                on(
                    tenant,
                    types.set_field_setting("profile", &name, "visibility", json!(visibility)),
                )
                .await
                .unwrap();
            }
        }
        // The other person's are between the two values the first person's have.
        let between: serde_json::Map<String, Value> = VISIBILITIES
            .iter()
            .map(|visibility| (format!("{visibility}_text"), json!("mmm")))
            .collect();
        sqlx::query(
            "UPDATE item SET fields = fields || $3 \
             WHERE tenant_id = $1 AND kind IN (4, 8) AND NOT id = ANY($2)",
        )
        .bind(tenant)
        .bind(&changing)
        .bind(Value::Object(between))
        .execute(&app.db)
        .await
        .unwrap();
        let (tag, other) = (Uuid::now_v7(), Uuid::now_v7());
        let mut made = Vec::new();
        make(tag, &mut made);
        let of = |visibility| made.iter().filter_map(move |s| over(s, visibility));
        let shapes: Vec<(&str, Shape)> = VISIBILITIES
            .into_iter()
            .flat_map(|visibility| of(visibility).map(move |s| (visibility, s)))
            .collect();
        assert!(shapes.len() > 20, "{} shapes", shapes.len());
        let held = |more: &[&str]| -> Vec<String> {
            let all = ["access content", "access user profiles"];
            all.iter().chain(more).map(|p| (*p).to_string()).collect()
        };
        let mut visitor = UserContext::anonymous();
        visitor.permissions = held(&[]);
        let viewers = [
            ("a visitor", visitor, 1),
            (
                "a member",
                UserContext::authenticated(Uuid::now_v7(), held(&[])),
                2,
            ),
            (
                "a manager",
                UserContext::authenticated(Uuid::now_v7(), held(&["administer users"])),
                3,
            ),
        ];
        let mut answers: Vec<Vec<Vec<Result<Value, String>>>> = Vec::new();
        for (text, tags) in [("aaa", json!([tag])), ("zzz", json!([other]))] {
            let mut fields = json!({});
            for visibility in VISIBILITIES {
                fields[format!("{visibility}_text")] = json!(text);
                fields[format!("{visibility}_tags")] = tags.clone();
            }
            hide(&app.db, &changing, &fields).await;
            let mut of_state = Vec::new();
            for (_, viewer, _) in &viewers {
                let run = async {
                    let (one, two) = shapes.split_at(shapes.len() / 2);
                    let part = async |shapes: &[(&str, Shape)]| {
                        let mut all = Vec::new();
                        for (_, shape) in shapes {
                            all.push(answer(app, shape, viewer).await);
                        }
                        all
                    };
                    let (mut a, b) = tokio::join!(part(one), part(two));
                    a.extend(b);
                    a
                };
                of_state.push(on(tenant, run).await);
            }
            answers.push(of_state);
        }
        let mut wrong: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (v, (who, _, sees)) in viewers.iter().enumerate() {
            let mut told = BTreeSet::new();
            for (i, (visibility, shape)) in shapes.iter().enumerate() {
                let shown = VISIBILITIES[..*sees].contains(visibility);
                let [one, two] = [0, 1].map(|state| listed(&answers[state][v][i]));
                if shown {
                    let managers = [0, 1].map(|state| listed(&answers[state][2][i]));
                    if one != two {
                        told.insert(*visibility);
                    }
                    if [&one, &two] != [&managers[0], &managers[1]] {
                        let what = format!("{one} and {two}, not {managers:?}: {}", shape.label);
                        wrong
                            .entry(format!("{who} is not shown {}", shape.group))
                            .or_default()
                            .push(what);
                    }
                } else if one != two {
                    let what = format!("{one} then {two}: {}", shape.label);
                    wrong
                        .entry(format!("{who} is told {}", shape.group))
                        .or_default()
                        .push(what);
                }
            }
            assert_eq!(told.len(), *sees, "{who} is told of {told:?}");
        }
        let first = |which: &Vec<String>| which[0].chars().take(600).collect::<String>();
        let lines: Vec<String> = wrong
            .iter()
            .map(|(group, which)| format!("{group}: {}, such as {}", which.len(), first(which)))
            .collect();
        assert!(
            wrong.is_empty(),
            "of {} shapes:\n{}",
            shapes.len(),
            lines.join("\n")
        );
    });
}
