#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A gather's access check reads the item's own columns (B631).
//!
//! A gather may give any of its fields the name of an item column: by label,
//! by a `fields.` path, or by projecting a joined table's column. None of
//! those may change who the access check thinks an item belongs to, what type,
//! status or stage it has, or which item it is. These tests run such gathers
//! on the access scan (an app whose one plugin votes on item access) and on
//! the counted page (an app with no plugin), through the service, the JSON API
//! and the export reader.
//!
//! Requires Postgres and Redis; runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test};
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, OnceLock};
use trovato_kernel::gather::{
    GatherQuery, GatherResult, GatherService, QueryContext, QueryDefinition, QueryDisplay,
};
use trovato_kernel::group::{GroupContentType, GroupRole, GroupType, GroupVisibility, RoleScope};
use trovato_kernel::models::ItemType;
use trovato_kernel::models::item_type::CreateItemType;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use trovato_kernel::telemetry::{RequestProfile, profile};
use uuid::Uuid;

/// The columns the access check reads.
const COLUMNS: [&str; 5] = ["id", "type", "status", "author_id", "stage_id"];

/// The scan cap of [`scanning`]: small, so a listing of eight items is past
/// it and its pager links carry anchors.
const MAX_SCAN: u32 = 4;

// ---------------------------------------------------------------------------
// Apps
// ---------------------------------------------------------------------------

/// Build `cell`'s app on the shared runtime, once. The statement listener is
/// the binary's one subscriber, installed before any app.
fn app_once(
    cell: &'static OnceLock<TestApp>,
    build: impl std::future::Future<Output = TestApp> + Send + 'static,
) -> &'static TestApp {
    static SUBSCRIBER: std::sync::Once = std::sync::Once::new();
    SUBSCRIBER.call_once(|| {
        use tracing_subscriber::layer::SubscriberExt;
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry()
                .with(trovato_kernel::telemetry::query_listener::query_listener()),
        )
        .expect("this file installs the only subscriber");
    });
    cell.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build))
            .join()
            .expect("app init thread panicked")
    })
}

/// An app with no plugin: an item gather is one count and one page query
/// wherever SQL decides access alone. It starts in turn with [`scanning`], of another
/// copy of this binary too: a plugin that is on for that start and not in this app's
/// directory would hide every field here (`plugin::field_guards`).
fn counted() -> &'static TestApp {
    static APP: OnceLock<TestApp> = OnceLock::new();
    app_once(&APP, async {
        let empty = tempfile::tempdir().expect("an empty plugins directory");
        let dir = empty.path().to_path_buf();
        common::boot_with_plugins_enabled(&[], move |config| {
            config.plugins_dirs = vec![dir];
            common::without_jit(config);
        })
        .await
    })
}

/// An app whose one plugin votes on item access (about types of its own), so
/// every item gather is read by the access scan, at most [`MAX_SCAN`]
/// candidates a request.
fn scanning() -> &'static TestApp {
    static APP: OnceLock<TestApp> = OnceLock::new();
    app_once(&APP, async {
        let dir = common::plugin_copy::copy_with_manifest("test_item_grant", str::to_string);
        let plugins = dir.clone();
        let app = common::boot_with_plugins_enabled(&["test_item_grant"], move |config| {
            config.plugins_dirs = vec![plugins];
            config.runtime.gather_access.max_scan = MAX_SCAN;
            common::without_jit(config);
        })
        .await;
        std::fs::remove_dir_all(&dir).ok();
        assert!(
            app.state.tap_registry().has_tap("tap_item_access"),
            "build the plugins first: ./scripts/ci-build-plugins.sh"
        );
        app
    })
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

/// Two types of a test's own, named after `sfx`.
struct Site {
    app: &'static TestApp,
    sfx: String,
    /// The type of the items the gathers list.
    listed: String,
    /// The type of the items a gather joins.
    joined: String,
}

/// An item to insert.
struct Seed<'a> {
    item_type: &'a str,
    title: &'a str,
    status: i16,
    author: Uuid,
    stage: Uuid,
    created: i64,
    fields: Value,
}

impl Site {
    async fn new(app: &'static TestApp) -> Self {
        let sfx = Uuid::now_v7().simple().to_string()[20..].to_string();
        let (db, groups) = (app.db.clone(), app.state.groups().clone());
        let like = format!("b631%{sfx}");
        defer_cleanup(move || async move {
            let group_types: Vec<String> = sqlx::query_scalar(
                "SELECT machine_name FROM group_type WHERE machine_name LIKE $1",
            )
            .bind(&like)
            .fetch_all(&db)
            .await
            .expect("the group types");
            for t in group_types {
                groups.delete_type(&t).await.expect("delete a group type");
            }
            for sql in [
                "DELETE FROM site_gather_query WHERE query_id LIKE $1",
                "DELETE FROM group_relationship WHERE group_id IN \
                 (SELECT id FROM item WHERE type LIKE $1)",
                "DELETE FROM group_stats WHERE group_id IN \
                 (SELECT id FROM item WHERE type LIKE $1)",
                "DELETE FROM item WHERE type LIKE $1",
                "DELETE FROM item_type WHERE type LIKE $1",
                "DELETE FROM stage_config WHERE machine_name LIKE $1",
                "DELETE FROM category_tag WHERE category_id = 'stages' AND label LIKE $1",
                "DELETE FROM users WHERE name LIKE $1",
            ] {
                sqlx::query(sql)
                    .bind(&like)
                    .execute(&db)
                    .await
                    .unwrap_or_else(|e| panic!("{sql}: {e}"));
            }
        });
        let site = Self {
            app,
            listed: format!("b631a{sfx}"),
            joined: format!("b631b{sfx}"),
            sfx,
        };
        for name in [&site.listed, &site.joined] {
            ItemType::create(
                &app.db,
                CreateItemType {
                    type_name: name.clone(),
                    label: name.clone(),
                    description: None,
                    has_title: Some(true),
                    title_label: Some("Title".to_string()),
                    plugin: "core".to_string(),
                    settings: Some(json!({ "fields": [] })),
                    kind: "content".to_string(),
                },
            )
            .await
            .expect("create the type");
        }
        site
    }

    async fn user(&self, what: &str) -> Uuid {
        let (id, name) = (Uuid::now_v7(), format!("b631{what}{}", self.sfx));
        sqlx::query("INSERT INTO users (id, name, pass, mail) VALUES ($1, $2, '', $3)")
            .bind(id)
            .bind(&name)
            .bind(format!("{name}@example.invalid"))
            .execute(&self.app.db)
            .await
            .expect("insert a user");
        id
    }

    async fn internal_stage(&self) -> Uuid {
        let (id, name) = (Uuid::now_v7(), format!("b631s{}", self.sfx));
        sqlx::query(
            "INSERT INTO category_tag (id, category_id, label, weight, created, changed) \
             VALUES ($1, 'stages', $2, 0, 1, 1)",
        )
        .bind(id)
        .bind(&name)
        .execute(&self.app.db)
        .await
        .expect("insert the stage");
        sqlx::query(
            "INSERT INTO stage_config (tag_id, machine_name, visibility, is_default) \
             VALUES ($1, $2, 'internal', false)",
        )
        .bind(id)
        .bind(&name)
        .execute(&self.app.db)
        .await
        .expect("configure the stage");
        id
    }

    async fn insert(&self, seed: Seed<'_>) -> Uuid {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, stage_id, created, changed, \
                               fields) VALUES ($1, $2, $3, $4, $5, $6, $7, $7, $8)",
        )
        .bind(id)
        .bind(seed.item_type)
        .bind(seed.title)
        .bind(seed.author)
        .bind(seed.status)
        .bind(seed.stage)
        .bind(seed.created)
        .bind(seed.fields)
        .execute(&self.app.db)
        .await
        .expect("insert an item");
        id
    }

    /// An item of the listed type whose own columns are `status`, `author`
    /// and `stage`, and beside it an item of the joined type with the same
    /// title, published and Live by `stand_author`. The listed item's fields
    /// hold the joined item's columns, under each column's name and under
    /// `stand_<column>`. Returns both ids.
    async fn pair(
        &self,
        title: &str,
        (status, author, stage): (i16, Uuid, Uuid),
        stand_author: Uuid,
    ) -> (Uuid, Uuid) {
        let stand = self
            .insert(Seed {
                item_type: &self.joined,
                title,
                status: 1,
                author: stand_author,
                stage: LIVE_STAGE_ID,
                created: 1,
                fields: json!({}),
            })
            .await;
        let values = [
            ("id", stand.to_string()),
            ("type", self.joined.clone()),
            ("status", "1".to_string()),
            ("author_id", stand_author.to_string()),
            ("stage_id", LIVE_STAGE_ID.to_string()),
        ];
        let fields: serde_json::Map<String, Value> = values
            .iter()
            .flat_map(|(c, v)| {
                [
                    ((*c).to_string(), json!(v)),
                    (format!("stand_{c}"), json!(v)),
                ]
            })
            .collect();
        let item = self
            .insert(Seed {
                item_type: &self.listed,
                title,
                status,
                author,
                stage,
                created: 1,
                fields: Value::Object(fields),
            })
            .await;
        (item, stand)
    }

    /// A gather of the listed type's items titled like `title`, newest first,
    /// with `fields`; a joined field reads the joined type's item of the same
    /// title, as `o`.
    fn gather(&self, title: &str, stage_aware: bool, fields: Value) -> QueryDefinition {
        let joins = fields
            .as_array()
            .is_some_and(|f| f.iter().any(|f| f.get("table_alias").is_some()));
        let relationships = if joins {
            json!([{
                "name": "o", "target_table": "item", "join_type": "inner",
                "local_field": "title", "foreign_field": "title",
                "conditions": [{"field": "type", "operator": "equals", "value": self.joined}]
            }])
        } else {
            json!([])
        };
        serde_json::from_value(json!({
            "base_table": "item",
            "item_type": self.listed,
            "stage_aware": stage_aware,
            "fields": fields,
            "relationships": relationships,
            "filters": [{"field": "title", "operator": "contains", "value": title}],
            "sorts": [{"field": "created", "direction": "desc", "nulls": null}]
        }))
        .expect("the definition")
    }
}

/// How a gather's field takes the name of an item column.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum By {
    /// A field labelled with the column's name.
    Label,
    /// A `fields.` path whose key is the column's name.
    Path,
    /// A joined item's column.
    Join,
}

const WAYS: [By; 3] = [By::Label, By::Path, By::Join];

/// The gather field that takes `column`'s name.
fn taking(column: &str, by: By) -> Value {
    match by {
        By::Label => json!({"field_name": format!("fields.stand_{column}"), "label": column}),
        By::Path => json!({"field_name": format!("fields.{column}")}),
        By::Join => json!({"field_name": column, "table_alias": "o"}),
    }
}

fn signed_in(id: Uuid, permissions: &[&str]) -> UserContext {
    UserContext::authenticated(id, permissions.iter().map(|p| p.to_string()).collect())
}

fn anonymous() -> UserContext {
    let mut viewer = UserContext::anonymous();
    viewer.permissions = vec!["access content".to_string()];
    viewer
}

/// An anonymous visitor whose role grants a type none of these items has: the
/// access scan reads their listings, where [`anonymous`]'s are counted by SQL
/// (B636a).
fn wider_anonymous() -> UserContext {
    let mut viewer = anonymous();
    viewer
        .permissions
        .push("view any something_else".to_string());
    viewer
}

fn as_viewer(viewer: &UserContext) -> QueryContext {
    QueryContext {
        current_user_id: viewer.authenticated.then_some(viewer.id),
        viewer: Some(viewer.clone()),
        ..Default::default()
    }
}

async fn read(
    app: &TestApp,
    definition: &QueryDefinition,
    per_page: u32,
    page: u32,
    context: &QueryContext,
) -> anyhow::Result<GatherResult> {
    app.state
        .gather()
        .execute_definition_with_stages(
            definition,
            &QueryDisplay {
                items_per_page: Some(per_page),
                ..Default::default()
            },
            page,
            HashMap::new(),
            &[LIVE_STAGE_ID],
            context,
        )
        .await
}

fn titles(result: &GatherResult) -> Vec<String> {
    result
        .items
        .iter()
        .map(|row| row["title"].as_str().expect("a title").to_string())
        .collect()
}

/// The keys of `row` that belong to the kernel.
fn reserved_keys(row: &Value) -> Vec<String> {
    row.as_object()
        .expect("a row is an object")
        .keys()
        .filter(|k| k.starts_with("_access_"))
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------
// Nobody sees what they may not
// ---------------------------------------------------------------------------

/// A gather that would show an item its viewer may not see if the access
/// check believed the gather's own field.
struct Hidden {
    name: String,
    definition: QueryDefinition,
    viewer: UserContext,
}

/// Every such gather over `site`: each column, taken each way, for a viewer
/// the stand in value would let in.
async fn hidden_cases(site: &Site) -> Vec<Hidden> {
    let app = site.app;
    let reader = site.user("reader").await;
    let other = site.user("other").await;
    let access = "access content";
    let mut cases = Vec::new();

    // Another account's draft, for a viewer the stand in makes its author, a
    // viewer who may see any item of the stand in's type, and one who may see
    // published items.
    let draft = format!("draft{}", site.sfx);
    site.pair(&draft, (0, other, LIVE_STAGE_ID), reader).await;
    let any_joined = format!("view any {}", site.joined);
    for (column, viewer) in [
        (
            "author_id",
            signed_in(reader, &[access, "view own unpublished content"]),
        ),
        ("type", signed_in(reader, &[access, &any_joined])),
        ("status", signed_in(reader, &[access])),
        ("status", anonymous()),
        // This one's scan reads drafts too, so the item check decides them.
        ("status", wider_anonymous()),
    ] {
        for by in WAYS {
            let fields = json!([{"field_name": "title"}, taking(column, by)]);
            let who = match (viewer.authenticated, viewer.permissions.len()) {
                (true, _) => "signed in",
                (false, 1) => "anonymous",
                (false, _) => "anonymous with a type grant",
            };
            cases.push(Hidden {
                name: format!("{column} by {by:?}, {who}"),
                definition: site.gather(&draft, true, fields),
                viewer: viewer.clone(),
            });
        }
    }

    // A published item on an Internal stage, read by a gather that names no
    // stage, for a visitor who may read Live.
    let staged = format!("staged{}", site.sfx);
    let internal = site.internal_stage().await;
    site.pair(&staged, (1, other, internal), reader).await;
    let mut stage_fields: Vec<(String, Value)> = WAYS
        .iter()
        .map(|by| (format!("{by:?}"), taking("stage_id", *by)))
        .collect();
    stage_fields.push((
        "a path the item has no field for".into(),
        json!({"field_name": "fields.absent", "label": "stage_id"}),
    ));
    stage_fields.push((
        "a plain column's label".into(),
        json!({"field_name": "changed", "label": "stage_id"}),
    ));
    for (how, field) in stage_fields {
        cases.push(Hidden {
            name: format!("stage_id by {how}, anonymous"),
            definition: site.gather(&staged, false, json!([{"field_name": "title"}, field])),
            viewer: anonymous(),
        });
    }

    // An item of a private group, for a viewer outside it, where the stand in
    // is an item in no group.
    let grouped = format!("grouped{}", site.sfx);
    let (item, _) = site.pair(&grouped, (1, other, LIVE_STAGE_ID), reader).await;
    let group_type = format!("b631g{}", site.sfx);
    let mut group = GroupType::new(&group_type, "B631 group", GroupVisibility::Private);
    group.content_types = vec![GroupContentType {
        item_type: site.listed.clone(),
        cardinality: 1,
    }];
    group.roles = vec![GroupRole {
        name: "member".to_string(),
        label: "member".to_string(),
        scope: RoleScope::Insider,
        site_roles: vec!["authenticated".to_string()],
        admin: false,
        permissions: vec!["view group".to_string(), "view content".to_string()],
    }];
    let groups = app.state.groups();
    groups.save_type(&group).await.expect("save the group type");
    app.state
        .items()
        .group_rules()
        .reload()
        .await
        .expect("reload the group types");
    let creator = UserContext::administrator(other, vec![]);
    let group = groups
        .create_group(&group_type, &format!("{} group", site.sfx), 1, &creator)
        .await
        .expect("create the group");
    groups
        .add_content(group.id, item)
        .await
        .expect("list the item in the group");
    for by in WAYS {
        cases.push(Hidden {
            name: format!("id by {by:?}, outside the item's private group"),
            definition: site.gather(
                &grouped,
                true,
                json!([{"field_name": "title"}, taking("id", by)]),
            ),
            viewer: signed_in(reader, &[access]),
        });
    }
    cases
}

/// Run every hidden case on `app`; panic naming each that showed the item,
/// counted it or failed.
async fn no_hidden_case_shows(app: &'static TestApp) {
    let site = Site::new(app).await;
    let cases = Box::pin(hidden_cases(&site)).await;
    let mut wrong = Vec::new();
    for case in &cases {
        match read(app, &case.definition, 10, 1, &as_viewer(&case.viewer)).await {
            Ok(result) if result.items.is_empty() && result.total == 0 => {}
            Ok(result) => wrong.push(format!(
                "{}: {} row(s), total {}",
                case.name,
                result.items.len(),
                result.total
            )),
            Err(e) => wrong.push(format!("{}: {e:#}", case.name)),
        }
    }
    assert!(
        wrong.is_empty(),
        "{} of {} gathers showed an item the viewer may not see:\n  {}",
        wrong.len(),
        cases.len(),
        wrong.join("\n  ")
    );
}

#[test]
fn a_field_named_like_an_item_column_never_shows_a_hidden_item_on_the_scan() {
    run_test(async {
        Box::pin(no_hidden_case_shows(scanning())).await;
    });
}

#[test]
fn a_field_named_like_an_item_column_never_shows_a_hidden_item_without_a_plugin() {
    run_test(async {
        Box::pin(no_hidden_case_shows(counted())).await;
    });
}

// ---------------------------------------------------------------------------
// Who may see the item gets what the gather asked for
// ---------------------------------------------------------------------------

#[test]
fn a_viewer_who_may_see_the_item_gets_the_value_the_gather_asked_for() {
    run_test(async {
        for app in [scanning(), counted()] {
            let site = Site::new(app).await;
            let (author, other) = (site.user("author").await, site.user("other").await);
            let title = format!("shown{}", site.sfx);
            let (_, stand) = site.pair(&title, (1, author, LIVE_STAGE_ID), other).await;
            let viewer = signed_in(site.user("reader").await, &["access content"]);
            for column in COLUMNS {
                let want = match column {
                    "id" => stand.to_string(),
                    "type" => site.joined.clone(),
                    "status" => "1".to_string(),
                    "author_id" => other.to_string(),
                    _ => LIVE_STAGE_ID.to_string(),
                };
                for by in WAYS {
                    let fields = json!([{"field_name": "title"}, taking(column, by)]);
                    let result = read(
                        app,
                        &site.gather(&title, true, fields),
                        10,
                        1,
                        &as_viewer(&viewer),
                    )
                    .await
                    .unwrap_or_else(|e| panic!("{column} by {by:?}: {e:#}"));
                    assert_eq!(
                        (result.items.len(), result.total),
                        (1, 1),
                        "{column} by {by:?}"
                    );
                    let row = &result.items[0];
                    let got = match &row[column] {
                        Value::String(s) => s.clone(),
                        v => v.to_string(),
                    };
                    assert_eq!(got, want, "{column} by {by:?}: {row}");
                    // Its fields, and what the service adds to a row that
                    // carries an id or an author, and nothing else.
                    let keys: BTreeSet<&str> = row
                        .as_object()
                        .expect("an object")
                        .keys()
                        .map(String::as_str)
                        .filter(|k| !matches!(*k, "url" | "author"))
                        .collect();
                    assert_eq!(keys, BTreeSet::from(["title", column]), "{row}");
                }
            }
            // A whole row read carries no kernel column either.
            let whole = site.gather(&title, true, json!([]));
            let result = read(app, &whole, 10, 1, &as_viewer(&viewer))
                .await
                .expect("the gather runs");
            assert_eq!(result.items.len(), 1);
            assert_eq!(reserved_keys(&result.items[0]), Vec::<String>::new());
        }
    });
}

/// The address of a row is its own item's, whatever the gather calls `id`:
/// the alias of an item the viewer may not see is not read through it.
#[test]
fn a_rows_url_is_its_own_items() {
    run_test(async {
        let app = scanning();
        let site = Site::new(app).await;
        let author = site.user("author").await;
        let title = format!("url{}", site.sfx);
        let (item, _) = site.pair(&title, (1, author, LIVE_STAGE_ID), author).await;
        let context = as_viewer(&wider_anonymous());
        for by in WAYS {
            let fields = json!([{"field_name": "title"}, taking("id", by)]);
            let result = read(app, &site.gather(&title, true, fields), 10, 1, &context)
                .await
                .expect("the gather runs");
            assert_eq!(
                result.items[0]["url"],
                json!(format!("/item/{item}")),
                "id by {by:?}"
            );
        }
    });
}

/// The byline the kernel gives a row that shows an `author_id` is its own
/// item's author, not the account the gather shows there.
#[test]
fn a_rows_byline_is_its_own_items_author() {
    run_test(async {
        let app = scanning();
        let site = Site::new(app).await;
        let (author, other) = (site.user("author").await, site.user("other").await);
        let title = format!("byline{}", site.sfx);
        site.pair(&title, (1, author, LIVE_STAGE_ID), other).await;
        let context = as_viewer(&wider_anonymous());
        for by in WAYS {
            let fields = json!([{"field_name": "title"}, taking("author_id", by)]);
            let result = read(app, &site.gather(&title, true, fields), 10, 1, &context)
                .await
                .expect("the gather runs");
            assert_eq!(
                result.items[0]["author"]["name"],
                json!(format!("b631author{}", site.sfx)),
                "author_id by {by:?}"
            );
        }
    });
}

// ---------------------------------------------------------------------------
// Page anchors
// ---------------------------------------------------------------------------

/// Eight drafts by `author`, `1` the oldest, each with a `stand_author_id`
/// field holding `author` and a `stand_id` naming no item. Their ids, newest
/// first.
async fn eight_drafts(site: &Site, title: &str, author: Uuid) -> Vec<Uuid> {
    let mut ids = Vec::new();
    for n in 1..=8 {
        ids.push(
            site.insert(Seed {
                item_type: &site.listed,
                title: &format!("{title} {n}"),
                status: 0,
                author,
                stage: LIVE_STAGE_ID,
                created: n,
                fields: json!({"stand_author_id": author, "stand_id": Uuid::now_v7()}),
            })
            .await,
        );
    }
    ids.reverse();
    ids
}

/// Follow "next" from page 1 to the end, one row a page: the titles in order,
/// and each page's number with the `page_at` it was read with.
async fn walk(
    app: &TestApp,
    definition: &QueryDefinition,
    viewer: &UserContext,
) -> (Vec<String>, Vec<(u32, Option<String>)>) {
    let mut context = as_viewer(viewer);
    let (mut seen, mut links) = (Vec::new(), Vec::new());
    let mut page = 1;
    loop {
        links.push((page, context.page_at.clone()));
        let result = read(app, definition, 1, page, &context)
            .await
            .unwrap_or_else(|e| panic!("page {page}: {e:#}"));
        seen.extend(titles(&result));
        if !result.has_next {
            return (seen, links);
        }
        if result.retry_at.is_some() {
            context.page_at.clone_from(&result.retry_at);
        } else {
            page += 1;
            context.page_at = result.page_at.get(&page).cloned();
        }
        assert!(links.len() < 40, "the pager never ends");
    }
}

/// Links that carry an anchor were made while the viewer could see every
/// item. Then one item becomes another account's. No link shows it, and every
/// link answers as the same gather without the shadowing field does: an
/// anchor that rests on the hidden item is not believed.
#[test]
fn a_page_anchor_never_reaches_a_hidden_item() {
    run_test(async {
        let app = scanning();
        let site = Site::new(app).await;
        let (author, other) = (site.user("author").await, site.user("other").await);
        let viewer = signed_in(author, &["access content", "view own unpublished content"]);
        let title = format!("anchor{}", site.sfx);
        let ids = eight_drafts(&site, &title, author).await;

        let plain = site.gather(&title, true, json!([{"field_name": "title"}]));
        let shadowed = site.gather(
            &title,
            true,
            json!([{"field_name": "title"}, taking("author_id", By::Label)]),
        );
        let (seen, plain_links) = walk(app, &plain, &viewer).await;
        let (seen_shadowed, links) = walk(app, &shadowed, &viewer).await;
        assert_eq!(seen.len(), 8, "{seen:?}");
        assert_eq!(seen, seen_shadowed);
        assert!(
            links.iter().filter(|(_, at)| at.is_some()).count() > 2,
            "links past the scan cap carry anchors: {links:?}"
        );

        for (place, hidden) in ids.iter().enumerate().rev() {
            let set_author = |to: Uuid| {
                sqlx::query("UPDATE item SET author_id = $2 WHERE id = $1")
                    .bind(*hidden)
                    .bind(to)
                    .execute(&app.db)
            };
            set_author(other).await.expect("give the item away");
            for ((page, at), (plain_page, plain_at)) in links.iter().zip(&plain_links).rev() {
                assert_eq!(page, plain_page);
                let with = |at: &Option<String>| QueryContext {
                    page_at: at.clone(),
                    ..as_viewer(&viewer)
                };
                let got = read(app, &shadowed, 1, *page, &with(at))
                    .await
                    .expect("the shadowed gather runs");
                let want = read(app, &plain, 1, *page, &with(plain_at))
                    .await
                    .expect("the plain gather runs");
                let gone = format!("{title} {}", 8 - place);
                assert!(
                    !titles(&got).contains(&gone),
                    "page {page} by {at:?} shows {gone}"
                );
                assert_eq!(
                    (titles(&got), got.total, got.has_next),
                    (titles(&want), want.total, want.has_next),
                    "page {page} by {at:?} with {gone} hidden"
                );
            }
            set_author(author).await.expect("give the item back");
        }
    });
}

/// A gather whose `id` is not the item's pages to its end: the anchor names
/// the item, not the gather's own `id`.
#[test]
fn a_gather_with_its_own_id_field_pages_past_the_scan_cap() {
    run_test(async {
        let app = scanning();
        let site = Site::new(app).await;
        let author = site.user("author").await;
        let viewer = signed_in(author, &["access content", "view own unpublished content"]);
        let title = format!("ownid{}", site.sfx);
        eight_drafts(&site, &title, author).await;
        let definition = site.gather(
            &title,
            true,
            json!([{"field_name": "title"}, taking("id", By::Label)]),
        );
        let (seen, _) = walk(app, &definition, &viewer).await;
        let want: Vec<String> = (1..=8).rev().map(|n| format!("{title} {n}")).collect();
        assert_eq!(seen, want);
    });
}

// ---------------------------------------------------------------------------
// The counted page and the scan
// ---------------------------------------------------------------------------

/// The first statement a page of `definition` reads with.
async fn first_statement(
    app: &TestApp,
    definition: &QueryDefinition,
    viewer: &UserContext,
) -> String {
    let request = Arc::new(RequestProfile::new(None, true));
    profile::scope(
        request.clone(),
        read(app, definition, 10, 1, &as_viewer(viewer)),
    )
    .await
    .expect("the gather runs");
    let statements = request.snapshot().statements;
    let begun = statements
        .iter()
        .position(|s| s.starts_with("set local statement_timeout"))
        .expect("the page's transaction");
    statements[begun + 1].clone()
}

/// A gather that takes the name of `id` or `type` is one count and one page
/// query where SQL decides, like any other, and shows what the scan shows.
#[test]
fn a_gather_with_its_own_id_or_type_is_decided_alike_by_sql_and_by_the_scan() {
    run_test(async {
        for column in ["id", "type"] {
            for by in WAYS {
                let mut answers = Vec::new();
                for (app, first) in [
                    (counted(), "select count(*)"),
                    (scanning(), "select jsonb_build_object"),
                ] {
                    let site = Site::new(app).await;
                    let (author, other) = (site.user("author").await, site.user("other").await);
                    let title = format!("paths{}", site.sfx);
                    for (what, status, by_whom) in [
                        ("published", 1, other),
                        ("own draft", 0, author),
                        ("hidden draft", 0, other),
                    ] {
                        let title = format!("{title} {what}");
                        site.pair(&title, (status, by_whom, LIVE_STAGE_ID), author)
                            .await;
                    }
                    let viewer =
                        signed_in(author, &["access content", "view own unpublished content"]);
                    let fields = json!([{"field_name": "title"}, taking(column, by)]);
                    let definition = site.gather(&title, true, fields);
                    let statement = first_statement(app, &definition, &viewer).await;
                    assert!(
                        statement.starts_with(first),
                        "{column} by {by:?}: {statement}"
                    );
                    let result = read(app, &definition, 10, 1, &as_viewer(&viewer))
                        .await
                        .expect("the gather runs");
                    let mut shown: Vec<String> = titles(&result)
                        .iter()
                        .map(|t| t.replace(&format!("{title} "), ""))
                        .collect();
                    shown.sort();
                    answers.push((shown, result.total));
                }
                let want = (vec!["own draft".to_string(), "published".to_string()], 2);
                assert_eq!(answers, [want.clone(), want], "{column} by {by:?}");
            }
        }
    });
}

// ---------------------------------------------------------------------------
// The JSON API and the export
// ---------------------------------------------------------------------------

/// One gather with a field labelled `author_id` that holds the viewer's
/// account id on every item: a published item of another account's, which the
/// viewer may see, and a draft of the same account's, which they may not.
struct Listed {
    definition: QueryDefinition,
    viewer: Uuid,
    published: Uuid,
}

async fn listed_for(site: &Site, viewer: Uuid) -> Listed {
    let other = site.user("other").await;
    let title = format!("surface{}", site.sfx);
    let mut made = Vec::new();
    for (what, status) in [("published", 1), ("hidden draft", 0)] {
        made.push(
            site.insert(Seed {
                item_type: &site.listed,
                title: &format!("{title} {what}"),
                status,
                author: other,
                stage: LIVE_STAGE_ID,
                created: 1,
                fields: json!({"stand_author_id": viewer}),
            })
            .await,
        );
    }
    Listed {
        definition: site.gather(
            &title,
            true,
            json!([{"field_name": "title"}, taking("author_id", By::Label)]),
        ),
        viewer,
        published: made[0],
    }
}

fn assert_only_the_published_row(rows: &[Value], viewer: Uuid) {
    assert_eq!(rows.len(), 1, "{rows:?}");
    let title = rows[0]["title"].as_str().expect("a title");
    assert!(title.ends_with(" published"), "{title}");
    assert_eq!(rows[0]["author_id"], json!(viewer), "{}", rows[0]);
    assert_eq!(reserved_keys(&rows[0]), Vec::<String>::new());
}

#[test]
fn the_json_api_checks_the_items_own_author() {
    run_test(async {
        let app = scanning();
        let site = Site::new(app).await;
        let (user, cookies) = common::user_holding(
            app,
            "b631api",
            &["access content", "view own unpublished content"],
        )
        .await;
        let db = app.db.clone();
        defer_cleanup(move || async move {
            sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(user)
                .execute(&db)
                .await
                .expect("remove the account");
        });
        let listed = listed_for(&site, user).await;
        let query_id = format!("b631api{}", site.sfx);
        app.state
            .gather()
            .register_query(GatherQuery {
                query_id: query_id.clone(),
                label: query_id.clone(),
                description: None,
                definition: listed.definition,
                display: QueryDisplay {
                    items_per_page: Some(10),
                    ..Default::default()
                },
                plugin: "core".to_string(),
                created: 0,
                changed: 0,
            })
            .await
            .expect("register the gather");
        let request = Request::get(format!("/api/v1/query/{query_id}/execute"))
            .header("x-forwarded-for", common::test_ip_for(&query_id))
            .body(Body::empty())
            .expect("a request");
        let response = app.request_with_cookies(request, &cookies).await;
        assert_eq!(response.status(), StatusCode::OK);
        let body = to_bytes(response.into_body(), 1024 * 1024)
            .await
            .expect("the body");
        let page: Value = serde_json::from_slice(&body).expect("JSON");
        app.state
            .gather()
            .delete_query(&query_id)
            .await
            .expect("remove the gather");
        assert_eq!(page["total"], json!(1), "{page}");
        assert_only_the_published_row(page["data"].as_array().expect("rows"), listed.viewer);
    });
}

#[test]
fn an_export_checks_the_items_own_author_and_pages_by_its_own_id() {
    run_test(async {
        let app = scanning();
        let site = Site::new(app).await;
        let viewer = signed_in(
            site.user("reader").await,
            &["access content", "view own unpublished content"],
        );
        let listed = listed_for(&site, viewer.id).await;
        let mut definition = listed.definition;
        // Its own `id` too: the cursor is the item's.
        definition
            .fields
            .push(serde_json::from_value(taking("id", By::Label)).expect("a field"));
        let gather = app.state.gather();
        let plan = gather
            .prepare_export(&definition, &as_viewer(&viewer))
            .await
            .unwrap_or_else(|e| panic!("the export was refused: {e:?}"));
        let window = gather
            .export_window(&plan, None, 10)
            .await
            .expect("the window");
        assert_only_the_published_row(&window.rows, viewer.id);
        assert_eq!((window.skipped, window.exhausted), (1, true));
        assert_eq!(window.rows[0]["id"], Value::Null, "no `stand_id` field");

        // Window by window, each from the item id the last one ended on.
        let first = gather
            .export_window(&plan, None, 1)
            .await
            .expect("the first window");
        assert_only_the_published_row(&first.rows, viewer.id);
        assert_eq!(first.last, Some(listed.published));
        let rest = gather
            .export_window(&plan, first.last, 1)
            .await
            .expect("the next window");
        assert_eq!((rest.rows.len(), rest.skipped), (0, 1));
    });
}

// ---------------------------------------------------------------------------
// The reserved prefix
// ---------------------------------------------------------------------------

#[test]
fn an_item_gather_may_not_name_an_output_key_with_the_kernels_prefix() {
    run_test(async {
        let app = scanning();
        let site = Site::new(app).await;
        let refused = [
            (
                json!([{"field_name": "fields.x", "label": "_access_id"}]),
                "_access_id",
            ),
            (
                json!([{"field_name": "fields._access_author_id"}]),
                "_access_author_id",
            ),
            (
                json!([{"field_name": "_access_kind", "table_alias": "o"}]),
                "_access_kind",
            ),
            (
                json!([{"field_name": "fields.x", "label": "_access_anything"}]),
                "_access_anything",
            ),
        ];
        let mut definitions: Vec<(QueryDefinition, &str)> = refused
            .into_iter()
            .map(|(fields, key)| (site.gather("x", true, fields), key))
            .collect();
        // An include is an output key too.
        let mut including = site.gather("x", true, json!([]));
        including.includes.insert(
            "_access_status".to_string(),
            serde_json::from_value(json!({
                "parent_field": "id", "child_field": "id",
                "definition": {"base_table": "item"}
            }))
            .expect("an include"),
        );
        definitions.push((including, "_access_status"));

        for (n, (definition, key)) in definitions.into_iter().enumerate() {
            let error = read(app, &definition, 10, 1, &as_viewer(&anonymous()))
                .await
                .expect_err("the run is refused");
            assert!(error.to_string().contains(key), "{key}: {error:#}");
            let saved = app
                .state
                .gather()
                .register_query(GatherQuery {
                    query_id: format!("b631p{n}{}", site.sfx),
                    label: "refused".to_string(),
                    definition,
                    ..Default::default()
                })
                .await
                .expect_err("the save is refused");
            assert!(saved.to_string().contains(key), "{key}: {saved:#}");
        }

        // Only item gathers: a record type's rows have no kernel columns.
        let record: QueryDefinition = serde_json::from_value(json!({
            "record_type": "b631_record",
            "fields": [{"field_name": "_access_id"}]
        }))
        .expect("the definition");
        let errors = GatherService::validate_definition(&record);
        assert!(errors.is_empty(), "{errors:?}");
    });
}
