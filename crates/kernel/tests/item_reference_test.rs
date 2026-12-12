#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The item reference index (BG15b): `item_reference` holds one row per item
//! that references another item, per field and per stage, written in each
//! item write's own transaction by every writer.
//!
//! These tests write through every path that writes items (`ItemService`
//! creates, updates and stage saves, stage publish and discard, `trovato
//! import`, config import of items, a plugin's `save-item`) and read the rows
//! back with SQL. `trovato references rebuild` runs as the binary, on a blog
//! of the test's own. The plans are read on a scratch database of their own.
//!
//! Every type here is named `bg15b_…`; each test removes its items, types,
//! stages and blogs when it ends, and the rows go with the items.

mod common;

use std::sync::Arc;

use common::{TestApp, defer_cleanup, run_test, shared_app};
use serde_json::{Value, json};
use trovato_kernel::models::{CreateItem, Item, UpdateItem};
use trovato_kernel::tap::{RequestServices, RequestState, UserContext};
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

/// The Live stage's id (`models::stage::LIVE_STAGE_ID`).
const LIVE: Uuid = trovato_kernel::models::stage::LIVE_STAGE_ID;

// =============================================================================
// Fixture
// =============================================================================

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[16..].to_string()
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// The fields of a source type: a single `RecordReference`, a multi value
/// one, and a plain `Text`.
fn source_fields(target_type: &str) -> Value {
    json!([
        { "field_name": "field_ref", "field_type": { "RecordReference": target_type },
          "label": "Ref" },
        { "field_name": "field_refs", "field_type": { "RecordReference": target_type },
          "label": "Refs", "cardinality": -1 },
        { "field_name": "field_plain", "field_type": { "Text": { "max_length": null } },
          "label": "Plain" }
    ])
}

/// Delete every item of `item_type` (on every blog), with what points at
/// them. The rows of `item_reference` go with the items.
async fn delete_items_of(pool: &sqlx::PgPool, item_type: &str) {
    for sql in [
        "DELETE FROM url_alias WHERE source IN \
         (SELECT '/item/' || id::text FROM item WHERE type = $1)",
        "DELETE FROM stage_item_revision WHERE item_id IN (SELECT id FROM item WHERE type = $1)",
        "DELETE FROM item WHERE type = $1",
    ] {
        let _ = sqlx::query(sql).bind(item_type).execute(pool).await;
    }
}

/// Remove every item of `item_type` when the test ends: registered after
/// the type's own cleanup, so it runs first.
fn forget_items_of(app: &TestApp, item_type: &str) {
    let pool = app.db.clone();
    let item_type = item_type.to_string();
    defer_cleanup(move || async move { delete_items_of(&pool, &item_type).await });
}

/// A content type `bg15b_<label>_<suffix>` with `fields`, removed with its
/// items when the test ends.
async fn content_type(app: &TestApp, label: &str, fields: Value) -> String {
    let name = format!("bg15b_{label}_{}", &suffix()[8..]);
    app.cleanup_content_type_on_exit(&name);
    forget_items_of(app, &name);
    app.state
        .content_types()
        .replace(&name, &name, None, json!({ "fields": fields }))
        .await
        .expect("register the type");
    name
}

/// A target type and a source type whose references name it.
async fn types(app: &TestApp, label: &str) -> (String, String) {
    let target = content_type(app, &format!("{label}_t"), json!([])).await;
    let source = content_type(app, &format!("{label}_s"), source_fields(&target)).await;
    (target, source)
}

fn new_item(item_type: &str, fields: Value) -> CreateItem {
    CreateItem {
        item_type: item_type.to_string(),
        title: format!("bg15b {}", suffix()),
        author_id: Uuid::nil(),
        status: Some(1),
        promote: Some(0),
        sticky: Some(0),
        fields: Some(fields),
        stage_id: None,
        language: None,
        log: None,
    }
}

fn no_change() -> UpdateItem {
    UpdateItem {
        title: None,
        status: None,
        promote: None,
        sticky: None,
        fields: None,
        log: None,
        stage_id: None,
        author_id: None,
        created: None,
    }
}

fn set_fields(fields: Value) -> UpdateItem {
    UpdateItem {
        fields: Some(fields),
        ..no_change()
    }
}

fn set_status(status: i16) -> UpdateItem {
    UpdateItem {
        status: Some(status),
        ..no_change()
    }
}

/// Create an item of `item_type` through `ItemService`.
async fn create(app: &TestApp, item_type: &str, fields: Value) -> Item {
    app.state
        .items()
        .create(new_item(item_type, fields), &admin())
        .await
        .expect("create the item")
}

/// Two targets of `target_type`.
async fn targets(app: &TestApp, target_type: &str) -> (Uuid, Uuid) {
    let a = create(app, target_type, json!({})).await.id;
    let b = create(app, target_type, json!({})).await.id;
    (a, b)
}

/// A row of `item_reference`: target, source, field, stage, whether the
/// source is Live and published.
type Row = (Uuid, Uuid, String, Uuid, bool);

fn row(target: Uuid, source: Uuid, field: &str, stage: Uuid, published: bool) -> Row {
    (target, source, field.to_string(), stage, published)
}

/// The rows whose source or target is one of `ids`, in key order.
async fn rows_of(app: &TestApp, ids: &[Uuid]) -> Vec<Row> {
    sqlx::query_as(
        "SELECT target_id, source_id, field, stage_id, source_live_published FROM item_reference \
         WHERE source_id = ANY($1) OR target_id = ANY($1) \
         ORDER BY target_id, source_id, field, stage_id",
    )
    .bind(ids)
    .fetch_all(&app.db)
    .await
    .expect("read the item references")
}

/// `expected` in the order [`rows_of`] reads.
fn sorted(mut expected: Vec<Row>) -> Vec<Row> {
    expected.sort();
    expected
}

/// The `tenant_id` of every row whose source is `source`.
async fn tenants_of(app: &TestApp, source: Uuid) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT DISTINCT tenant_id FROM item_reference WHERE source_id = $1")
        .bind(source)
        .fetch_all(&app.db)
        .await
        .unwrap()
}

/// A blog of its own, removed when the test ends (after the items on it,
/// whose cleanup is registered later and so runs first).
async fn blog(app: &TestApp, label: &str) -> (Uuid, String) {
    let machine = format!("bg15b-{label}-{}", &suffix()[8..]);
    let tenant = trovato_kernel::models::tenant::Tenant::create(&app.db, &machine, &machine)
        .await
        .expect("create a blog")
        .id;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM url_alias WHERE tenant_id = $1",
            "DELETE FROM stage_item_revision WHERE item_id IN \
             (SELECT id FROM item WHERE tenant_id = $1)",
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM item_revision WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&pool).await;
        }
    });
    (tenant, machine)
}

/// `future` run as a request on `tenant`'s own host.
async fn on_blog<F: std::future::Future>(tenant: Uuid, future: F) -> F::Output {
    tenant_scope::scope(
        Scope {
            tenant,
            network_host: false,
        },
        Box::pin(future),
    )
    .await
}

/// A stage, removed with what is on it when the test ends.
async fn stage(app: &TestApp, prefix: &str) -> Uuid {
    let id = common::create_test_stage(app, prefix).await;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM stage_item_revision WHERE stage_id = $1",
            "DELETE FROM stage_deletion WHERE stage_id = $1",
            "DELETE FROM url_alias WHERE stage_id = $1",
            "DELETE FROM menu_link WHERE stage_id = $1",
            "DELETE FROM item WHERE stage_id = $1",
            "DELETE FROM stage_publish WHERE stage_id = $1",
            "DELETE FROM stage_config WHERE tag_id = $1",
            "DELETE FROM category_tag WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&pool).await;
        }
    });
    id
}

/// The two references every writer test gives its item.
fn two_references(a: Uuid, b: Uuid) -> Value {
    json!({ "field_ref": a.to_string(), "field_refs": [b.to_string()], "field_plain": "x" })
}

/// The Live rows of an item `source` holding [`two_references`].
fn two_rows(a: Uuid, b: Uuid, source: Uuid) -> Vec<Row> {
    sorted(vec![
        row(a, source, "field_ref", LIVE, true),
        row(b, source, "field_refs", LIVE, true),
    ])
}

// =============================================================================
// Every writer
// =============================================================================

/// `ItemService` create: two references, two Live rows, on the item's blog.
#[test]
fn an_item_service_create_writes_a_row_per_reference() {
    run_test(async {
        let app = shared_app().await;
        let (target, source) = types(app, "create").await;
        let (a, b) = targets(app, &target).await;
        let item = create(app, &source, two_references(a, b)).await;
        assert_eq!(rows_of(app, &[item.id]).await, two_rows(a, b, item.id));
        let blog: Uuid = sqlx::query_scalar("SELECT tenant_id FROM item WHERE id = $1")
            .bind(item.id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(tenants_of(app, item.id).await, vec![blog]);
    });
}

fn import_line(id: Uuid, item_type: &str, fields: Value) -> Value {
    json!({
        "type": "item", "id": id, "item_type": item_type, "title": format!("bg15b {id}"),
        "author_id": Uuid::nil(), "created": 1_388_534_400_i64, "changed": 1_388_534_400_i64,
        "fields": fields
    })
}

async fn import(app: &TestApp, lines: &[Value]) {
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    trovato_kernel::import::import(&app.state, text.as_bytes(), false)
        .await
        .expect("the import");
}

/// `trovato import`: two references, two rows; a second import dropping one
/// drops its row.
#[test]
fn trovato_import_writes_a_row_per_reference() {
    run_test(async {
        let app = shared_app().await;
        let (target, source) = types(app, "import").await;
        let (a, b) = targets(app, &target).await;
        let id = Uuid::now_v7();
        import(app, &[import_line(id, &source, two_references(a, b))]).await;
        assert_eq!(rows_of(app, &[id]).await, two_rows(a, b, id));

        import(
            app,
            &[import_line(
                id,
                &source,
                json!({ "field_ref": a.to_string() }),
            )],
        )
        .await;
        assert_eq!(
            rows_of(app, &[id]).await,
            vec![row(a, id, "field_ref", LIVE, true)],
            "the import that drops a reference drops its row"
        );
    });
}

/// `trovato import` of a source whose line comes before the line that
/// creates its target: the target's row is written all the same.
#[test]
fn an_import_naming_an_item_a_later_line_creates_writes_its_row() {
    run_test(async {
        let app = shared_app().await;
        let (target, source) = types(app, "order").await;
        let (a, _) = targets(app, &target).await;
        let id = Uuid::now_v7();
        let later = Uuid::now_v7();
        import(
            app,
            &[
                import_line(
                    id,
                    &source,
                    json!({ "field_ref": later.to_string(), "field_refs": [a.to_string()] }),
                ),
                import_line(later, &target, json!({})),
            ],
        )
        .await;
        assert_eq!(rows_of(app, &[id]).await, two_rows(later, a, id));
    });
}

fn config_item(
    id: Uuid,
    item_type: &str,
    fields: Value,
) -> trovato_kernel::config_storage::ConfigEntity {
    let item: trovato_kernel::config_storage::ConfigItem = serde_json::from_value(json!({
        "id": id, "type": item_type, "title": format!("bg15b {id}"), "fields": fields,
    }))
    .expect("a config item");
    trovato_kernel::config_storage::ConfigEntity::Item(item)
}

/// Config import of an item: two references, two rows; importing it again
/// with one drops the other's row.
#[test]
fn config_import_of_an_item_writes_a_row_per_reference() {
    run_test(async {
        let app = shared_app().await;
        let (target, source) = types(app, "config").await;
        let (a, b) = targets(app, &target).await;
        let id = Uuid::now_v7();
        app.config_storage()
            .save(&config_item(id, &source, two_references(a, b)))
            .await
            .expect("the config import");
        assert_eq!(rows_of(app, &[id]).await, two_rows(a, b, id));

        app.config_storage()
            .save(&config_item(
                id,
                &source,
                json!({ "field_refs": [b.to_string()] }),
            ))
            .await
            .expect("the second config import");
        assert_eq!(
            rows_of(app, &[id]).await,
            vec![row(b, id, "field_refs", LIVE, true)]
        );
    });
}

/// The YAML of a config item file (its fields in flow style, as JSON).
fn config_item_yaml(id: Uuid, item_type: &str, fields: &Value) -> String {
    format!("id: {id}\ntype: {item_type}\ntitle: bg15b {id}\nstatus: 1\nfields: {fields}\n")
}

/// `trovato config import` of a source whose file sorts before the file of
/// its target: the target's row is written all the same.
#[test]
fn a_config_import_naming_an_item_a_later_file_holds_writes_its_row() {
    run_test(async {
        let app = shared_app().await;
        let (target, source) = types(app, "cfgorder").await;
        let (a, _) = targets(app, &target).await;
        // Ids in time order, so the source's file sorts first.
        let id = Uuid::now_v7();
        let later = Uuid::now_v7();
        let dir = tempfile::tempdir().expect("a config directory");
        std::fs::write(
            dir.path().join(format!("item.{id}.yml")),
            config_item_yaml(
                id,
                &source,
                &json!({ "field_ref": later.to_string(), "field_refs": [a.to_string()] }),
            ),
        )
        .unwrap();
        std::fs::write(
            dir.path().join(format!("item.{later}.yml")),
            config_item_yaml(later, &target, &json!({})),
        )
        .unwrap();
        trovato_kernel::config_storage::yaml::import_config(
            app.config_storage().as_ref(),
            &app.db,
            dir.path(),
            false,
        )
        .await
        .expect("the config import");
        assert_eq!(rows_of(app, &[id]).await, two_rows(later, a, id));
    });
}

/// An item service whose dispatcher has `test_item_writer` loaded, so a
/// plugin's `save-item` reaches it. Loaded into this service only: the
/// plugin is never enabled in the database.
fn plugin_writer(
    app: &TestApp,
) -> (
    Arc<trovato_kernel::tap::TapDispatcher>,
    RequestServices,
    Arc<trovato_kernel::content::ItemService>,
) {
    use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
    use trovato_kernel::tap::{TapDispatcher, TapRegistry};

    let name = "test_item_writer";
    let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("create runtime");
    runtime
        .load_plugin(&common::project_root().join("plugins").join(name))
        .unwrap_or_else(|e| panic!("load the {name} fixture (build the plugins first): {e:#}"));
    let runtime = Arc::new(runtime);
    let registry = Arc::new(TapRegistry::from_plugins(&runtime));
    let dispatcher = Arc::new(TapDispatcher::new(Arc::clone(&runtime), registry));
    let services =
        RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new())
            .with_plugin_runtime(Arc::clone(&runtime));
    let items = Arc::new(trovato_kernel::content::ItemService::new(
        app.db.clone(),
        Arc::clone(&dispatcher),
        services.clone(),
        std::time::Duration::from_secs(60),
        None,
        None,
        Default::default(),
    ));
    services.set_item_service(&items);
    (dispatcher, services, items)
}

/// A plugin's `save-item`: two references, two rows.
#[test]
fn a_plugin_save_item_writes_a_row_per_reference() {
    run_test(async {
        let app = shared_app().await;
        let (target, source) = types(app, "plugin").await;
        let (a, b) = targets(app, &target).await;
        let (dispatcher, services, _items) = plugin_writer(app);
        let payload = json!({
            "type": source, "title": "bg15b plugin", "fields": two_references(a, b),
            "keep": true
        });
        let result = dispatcher
            .dispatch_to_plugin(
                "tap_queue_worker",
                &payload.to_string(),
                "test_item_writer",
                RequestState::new(admin(), services.clone()),
            )
            .await
            .expect("the fixture ran");
        let out: Value = serde_json::from_str(&result.output).unwrap();
        let id: Uuid = out["id"]
            .as_str()
            .unwrap_or_else(|| panic!("the plugin created an item: {out}"))
            .parse()
            .unwrap();
        // A plugin's create is unpublished unless it says otherwise
        // (`host::item`), so its rows are not published.
        assert_eq!(
            rows_of(app, &[id]).await,
            sorted(vec![
                row(a, id, "field_ref", LIVE, false),
                row(b, id, "field_refs", LIVE, false),
            ])
        );
    });
}

// =============================================================================
// Updates and deletes
// =============================================================================

/// An update dropping one reference drops its row; deleting the target of
/// the other deletes that row; deleting the source deletes the rest.
#[test]
fn an_update_drops_a_gone_reference_and_deleting_either_side_deletes_the_rows() {
    run_test(async {
        let app = shared_app().await;
        let (target, source) = types(app, "update").await;
        let (a, b) = targets(app, &target).await;
        let item = create(app, &source, two_references(a, b)).await;
        let other = create(app, &source, two_references(a, b)).await;

        app.state
            .items()
            .update(
                item.id,
                set_fields(json!({ "field_ref": a.to_string(), "field_plain": "y" })),
                &admin(),
            )
            .await
            .expect("the update")
            .expect("the item");
        assert_eq!(
            rows_of(app, &[item.id]).await,
            vec![row(a, item.id, "field_ref", LIVE, true)],
            "the dropped reference's row is gone"
        );

        // Deleting a target deletes every row that names it.
        assert!(
            app.state
                .items()
                .delete(a, &admin())
                .await
                .expect("delete a")
        );
        assert_eq!(rows_of(app, &[item.id]).await, vec![]);
        assert_eq!(
            rows_of(app, &[other.id]).await,
            vec![row(b, other.id, "field_refs", LIVE, true)]
        );

        // Deleting a source deletes its rows.
        assert!(
            app.state
                .items()
                .delete(other.id, &admin())
                .await
                .expect("delete the source")
        );
        assert_eq!(rows_of(app, &[other.id, b]).await, vec![]);
    });
}

/// A reference to the item itself writes no row; a reference to an id that
/// is no item writes none either.
#[test]
fn a_self_reference_writes_no_row() {
    run_test(async {
        let app = shared_app().await;
        let (target, source) = types(app, "self").await;
        let (a, _) = targets(app, &target).await;
        let item = create(app, &source, json!({ "field_ref": a.to_string() })).await;
        app.state
            .items()
            .update(
                item.id,
                set_fields(json!({
                    "field_ref": item.id.to_string(),
                    "field_refs": [a.to_string(), Uuid::now_v7().to_string()]
                })),
                &admin(),
            )
            .await
            .expect("the update")
            .expect("the item");
        assert_eq!(
            rows_of(app, &[item.id]).await,
            vec![row(a, item.id, "field_refs", LIVE, true)],
            "no row for the item itself, nor for an id that is no item"
        );
    });
}

/// A reference to an item of another blog writes no row, written or
/// rebuilt.
#[test]
fn a_reference_to_another_blogs_item_writes_no_row() {
    run_test(async {
        let app = shared_app().await;
        let (mine, machine) = blog(app, "mine").await;
        let (theirs, _) = blog(app, "theirs").await;
        let (target, source) = types(app, "foreign").await;
        let (foreign, _) = on_blog(theirs, targets(app, &target)).await;
        let (own, _) = on_blog(mine, targets(app, &target)).await;
        let item = on_blog(mine, create(app, &source, two_references(foreign, own))).await;
        let only_own = vec![row(own, item.id, "field_refs", LIVE, true)];
        assert_eq!(
            rows_of(app, &[item.id]).await,
            only_own,
            "no row names another blog's item"
        );
        rebuild_blog(&machine).await;
        assert_eq!(
            rows_of(app, &[item.id]).await,
            only_own,
            "nor after a rebuild"
        );
    });
}

/// A network wide write of a blog's item (a job or command, outside any
/// blog's scope) judges it by the blog's own type: a type only that blog
/// has, whose field names items.
#[test]
fn a_network_wide_write_of_a_blogs_item_uses_the_blogs_type() {
    run_test(async {
        let app = shared_app().await;
        let (tenant, _) = blog(app, "owntype").await;
        let target = content_type(app, "owntype_t", json!([])).await;
        let source = format!("bg15b_own_{}", &suffix()[8..]);
        forget_items_of(app, &source);
        sqlx::query(
            "INSERT INTO blog_item_type (tenant_id, type, label, settings) \
             VALUES ($1, $2, $2, $3)",
        )
        .bind(tenant)
        .bind(&source)
        .bind(json!({ "fields": source_fields(&target) }))
        .execute(&app.db)
        .await
        .expect("the blog's own type");
        let (a, b) = on_blog(tenant, targets(app, &target)).await;
        let id = Uuid::now_v7();
        on_blog(
            tenant,
            app.config_storage().save(&config_item(
                id,
                &source,
                json!({ "field_ref": a.to_string() }),
            )),
        )
        .await
        .expect("the blog's save");
        assert_eq!(
            rows_of(app, &[id]).await,
            vec![row(a, id, "field_ref", LIVE, true)]
        );

        // Outside any scope, as a network wide job or a command runs.
        app.state
            .items()
            .update(
                id,
                set_fields(json!({ "field_refs": [b.to_string()] })),
                &admin(),
            )
            .await
            .expect("the network wide update")
            .expect("the item");
        assert_eq!(
            rows_of(app, &[id]).await,
            vec![row(b, id, "field_refs", LIVE, true)],
            "the network wide write rewrote the rows by the blog's type"
        );
    });
}

/// Unpublishing the source clears `source_live_published` on its rows;
/// publishing it again sets it.
#[test]
fn the_sources_status_sets_source_live_published() {
    run_test(async {
        let app = shared_app().await;
        let (target, source) = types(app, "status").await;
        let (a, b) = targets(app, &target).await;
        let item = create(app, &source, two_references(a, b)).await;

        app.state
            .items()
            .update(item.id, set_status(0), &admin())
            .await
            .expect("unpublish")
            .expect("the item");
        assert_eq!(
            rows_of(app, &[item.id]).await,
            sorted(vec![
                row(a, item.id, "field_ref", LIVE, false),
                row(b, item.id, "field_refs", LIVE, false),
            ]),
            "an unpublished source's rows are not published"
        );

        app.state
            .items()
            .update(item.id, set_status(1), &admin())
            .await
            .expect("publish")
            .expect("the item");
        assert_eq!(rows_of(app, &[item.id]).await, two_rows(a, b, item.id));
    });
}

// =============================================================================
// Stages
// =============================================================================

/// A reference added in a stage revision has rows with the stage's id; a
/// Live edit of the same item leaves them; the publish moves them to Live.
#[test]
fn a_stage_reference_survives_a_live_edit_and_moves_to_live_at_publish() {
    run_test(async {
        let app = shared_app().await;
        let (target, source) = types(app, "stage").await;
        let s = stage(app, "bg15bs").await;
        let (a, b) = targets(app, &target).await;
        let item = create(app, &source, json!({ "field_ref": a.to_string() })).await;

        app.state
            .items()
            .update_in_stage(item.id, set_fields(two_references(a, b)), s, &admin())
            .await
            .expect("the stage save")
            .expect("the item");
        assert_eq!(
            rows_of(app, &[item.id]).await,
            sorted(vec![
                row(a, item.id, "field_ref", LIVE, true),
                row(a, item.id, "field_ref", s, false),
                row(b, item.id, "field_refs", s, false),
            ]),
            "the stage revision's references carry the stage"
        );

        // A Live edit dropping Live's reference leaves the stage's rows.
        app.state
            .items()
            .update(
                item.id,
                set_fields(json!({ "field_plain": "edited" })),
                &admin(),
            )
            .await
            .expect("the Live edit")
            .expect("the item");
        assert_eq!(
            rows_of(app, &[item.id]).await,
            sorted(vec![
                row(a, item.id, "field_ref", s, false),
                row(b, item.id, "field_refs", s, false),
            ]),
            "a Live edit never drops a stage's reference"
        );

        let result = app.stage().publish(s).await.expect("publish");
        assert!(result.success, "{result:?}");
        assert_eq!(
            rows_of(app, &[item.id]).await,
            two_rows(a, b, item.id),
            "the publish moves the stage's references to Live"
        );
    });
}

/// A discard deletes the stage's rows and leaves Live's.
#[test]
fn a_discard_deletes_the_stages_rows() {
    run_test(async {
        let app = shared_app().await;
        let (target, source) = types(app, "discard").await;
        let s = stage(app, "bg15bd").await;
        let (a, b) = targets(app, &target).await;
        let item = create(app, &source, json!({ "field_ref": a.to_string() })).await;
        app.state
            .items()
            .update_in_stage(
                item.id,
                set_fields(json!({ "field_refs": [b.to_string()] })),
                s,
                &admin(),
            )
            .await
            .expect("the stage save")
            .expect("the item");
        assert_eq!(
            rows_of(app, &[item.id]).await,
            sorted(vec![
                row(a, item.id, "field_ref", LIVE, true),
                row(b, item.id, "field_refs", s, false),
            ])
        );

        app.stage()
            .discard(s, &admin(), &format!("revision:{}", item.id))
            .await
            .expect("discard");
        assert_eq!(
            rows_of(app, &[item.id]).await,
            vec![row(a, item.id, "field_ref", LIVE, true)],
            "the stage's rows are gone, Live's kept"
        );

        // A new item made in the stage: its rows carry the stage, and the
        // publish moves them to Live.
        let mut input = new_item(&source, json!({ "field_ref": b.to_string() }));
        input.stage_id = Some(s);
        let fresh = app
            .state
            .items()
            .create(input, &admin())
            .await
            .expect("a new item in the stage");
        assert_eq!(
            rows_of(app, &[fresh.id]).await,
            vec![row(b, fresh.id, "field_ref", s, false)]
        );
        let result = app.stage().publish(s).await.expect("publish");
        assert!(result.success, "{result:?}");
        assert_eq!(
            rows_of(app, &[fresh.id]).await,
            vec![row(b, fresh.id, "field_ref", LIVE, true)]
        );
    });
}

// =============================================================================
// The rebuild
// =============================================================================

/// Run `trovato references rebuild --blog <machine>` against the suite's
/// database, with a clean environment, and return what it printed.
async fn rebuild_blog(machine: &str) -> String {
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", trovato_test_utils::env::database_url())
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "5")
        .env("RUST_LOG", "warn")
        .env("TEMPLATES_DIR", common::project_root().join("templates"))
        .env("STATIC_DIR", common::project_root().join("static"))
        .env("COOKIE_SECURE", "never")
        .args(["references", "rebuild", "--blog", machine])
        .kill_on_drop(true)
        .output()
        .await
        .expect("run trovato");
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    assert!(
        out.status.success(),
        "trovato references rebuild failed: {:?}\n--- stdout\n{stdout}--- stderr\n{}",
        out.status.code(),
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

/// `trovato references rebuild` on a blog whose rows were deleted writes
/// exactly the rows the writes wrote, a stage revision's included, and a
/// second run changes nothing.
#[test]
fn the_rebuild_yields_exactly_the_incremental_rows() {
    run_test(async {
        let app = shared_app().await;
        let (tenant, machine) = blog(app, "rebuild").await;
        let (target, source) = types(app, "rebuild").await;
        let s = stage(app, "bg15br").await;
        let (ids, before) = on_blog(tenant, async {
            let (a, b) = targets(app, &target).await;
            let one = create(app, &source, two_references(a, b)).await;
            let two = create(
                app,
                &source,
                json!({ "field_refs": [a.to_string(), b.to_string()] }),
            )
            .await;
            let off = create(app, &source, json!({ "field_ref": b.to_string() })).await;
            app.state
                .items()
                .update(off.id, set_status(0), &admin())
                .await
                .unwrap()
                .unwrap();
            app.state
                .items()
                .update_in_stage(
                    one.id,
                    set_fields(json!({ "field_refs": [a.to_string()] })),
                    s,
                    &admin(),
                )
                .await
                .unwrap()
                .unwrap();
            let ids = vec![a, b, one.id, two.id, off.id];
            let before = rows_of(app, &ids).await;
            (ids, before)
        })
        .await;
        assert_eq!(before.len(), 6, "the writes' rows: {before:?}");
        assert_eq!(tenants_of(app, ids[2]).await, vec![tenant]);

        sqlx::query("DELETE FROM item_reference WHERE source_id = ANY($1)")
            .bind(&ids)
            .execute(&app.db)
            .await
            .unwrap();
        assert_eq!(rows_of(app, &ids).await, vec![]);

        let printed = rebuild_blog(&machine).await;
        assert_eq!(
            rows_of(app, &ids).await,
            before,
            "the rebuild writes the rows the writes wrote"
        );
        assert_eq!(tenants_of(app, ids[2]).await, vec![tenant]);
        assert!(
            printed.contains("5 items") && printed.contains("6 references"),
            "the rebuild prints its count: {printed}"
        );

        rebuild_blog(&machine).await;
        assert_eq!(
            rows_of(app, &ids).await,
            before,
            "a second run changes nothing"
        );
    });
}

/// The rebuild writes the rows of an item whose id is the nil uuid (config
/// import accepts one), on a scratch database of its own.
#[test]
fn the_rebuild_writes_the_rows_of_the_nil_id() {
    run_test(async {
        let db = trovato_test_utils::ScratchDb::create("bg15b_nil").await;
        trovato_kernel::db::run_migrations(db.pool())
            .await
            .expect("migrate");
        let pool = db.pool();
        sqlx::query(
            "INSERT INTO item_type (type, label, plugin, settings) VALUES ($1, $1, 'core', $2)",
        )
        .bind("bg15b_nil")
        .bind(json!({ "fields": source_fields("page") }))
        .execute(pool)
        .await
        .expect("the source type");
        let target = Uuid::now_v7();
        for (id, item_type, fields) in [
            (target, "page", json!({})),
            (
                Uuid::nil(),
                "bg15b_nil",
                json!({ "field_ref": target.to_string() }),
            ),
        ] {
            sqlx::query(
                "INSERT INTO item (id, type, title, author_id, status, created, changed, \
                                   promote, sticky, fields, language, item_group_id) \
                 VALUES ($1, $2, 'bg15b', $3, 1, 1, 1, 0, 0, $4, 'en', $1)",
            )
            .bind(id)
            .bind(item_type)
            .bind(Uuid::nil())
            .bind(fields)
            .execute(pool)
            .await
            .expect("an item");
        }
        let report = trovato_kernel::content::references::rebuild(
            pool,
            trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
        )
        .await
        .expect("the rebuild");
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT target_id, source_id, field, stage_id, source_live_published \
             FROM item_reference",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(
            rows,
            vec![row(target, Uuid::nil(), "field_ref", LIVE, true)],
            "the nil id's row is written"
        );
        assert_eq!(report.references, 1);
    });
}

// =============================================================================
// Plans
// =============================================================================

/// Every node of `plan` and its children.
fn nodes(plan: &Value) -> Vec<&Value> {
    let mut out = vec![plan];
    if let Some(children) = plan["Plans"].as_array() {
        for child in children {
            out.extend(nodes(child));
        }
    }
    out
}

/// The plan of `sql` with `id` bound to `$1`.
async fn plan_of(pool: &sqlx::PgPool, sql: &str, id: Uuid) -> Value {
    let plan: Value =
        sqlx::query_scalar(sqlx::AssertSqlSafe(format!("EXPLAIN (FORMAT JSON) {sql}")))
            .bind(id)
            .fetch_one(pool)
            .await
            .unwrap_or_else(|e| panic!("explain {sql}: {e}"));
    plan[0]["Plan"].clone()
}

/// Whether `plan` reads `item_reference` through `index`, and never by a
/// sequential scan.
fn uses_index(plan: &Value, index: &str) -> bool {
    let all = nodes(plan);
    let scans_table = all
        .iter()
        .any(|n| n["Node Type"] == "Seq Scan" && n["Relation Name"] == "item_reference");
    !scans_table && all.iter().any(|n| n["Index Name"] == index)
}

/// The per item read uses `item_reference_source` and the published usage
/// probe `item_reference_published`, at production scale: 20,000 items and
/// 40,000 rows seeded on a scratch database, then the table's and its
/// indexes' `reltuples` scaled to 10,000,000 rows after `ANALYZE`, with
/// autovacuum off for the table so nothing writes them back.
#[test]
fn the_per_item_read_and_the_published_probe_use_their_indexes() {
    run_test(async {
        let db = trovato_test_utils::ScratchDb::create("bg15b_plans").await;
        trovato_kernel::db::run_migrations(db.pool())
            .await
            .expect("migrate");
        let pool = db.pool();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
                               sticky, fields, language, item_group_id) \
             SELECT md5('bg15b:' || n)::uuid, 'page', 'seed ' || n, $1, 1, n, n, 0, 0, '{}', \
                    'en', md5('bg15b:' || n)::uuid \
             FROM generate_series(1, 20000) n",
        )
        .bind(Uuid::nil())
        .execute(pool)
        .await
        .expect("seed the items");
        sqlx::query(
            "INSERT INTO item_reference (target_id, source_id, field, stage_id, \
                                         source_live_published, tenant_id) \
             SELECT md5('bg15b:' || (1 + (n * k) % 20000))::uuid, md5('bg15b:' || n)::uuid, \
                    'field_' || k, $1, n % 10 <> 0, i.tenant_id \
             FROM generate_series(1, 20000) n, (VALUES (7), (13)) AS m(k), item i \
             WHERE i.id = md5('bg15b:' || n)::uuid",
        )
        .bind(LIVE)
        .execute(pool)
        .await
        .expect("seed the references");
        for sql in [
            "ALTER TABLE item_reference SET (autovacuum_enabled = false)",
            "ANALYZE item_reference",
            // Ten million rows in the pages the table has: the planner scales
            // its estimates by `reltuples / relpages`.
            "UPDATE pg_class SET reltuples = reltuples * 250 WHERE oid IN \
             ('item_reference'::regclass, 'item_reference_pkey'::regclass, \
              'item_reference_source'::regclass, 'item_reference_published'::regclass)",
        ] {
            sqlx::query(sql).execute(pool).await.expect(sql);
        }
        let one: Uuid = sqlx::query_scalar("SELECT md5('bg15b:' || 4242)::uuid")
            .fetch_one(pool)
            .await
            .unwrap();

        let per_item = plan_of(
            pool,
            "SELECT target_id, field, stage_id, source_live_published FROM item_reference \
             WHERE source_id = $1",
            one,
        )
        .await;
        assert!(
            uses_index(&per_item, "item_reference_source"),
            "the per item read uses item_reference_source: {per_item:#}"
        );

        let probe = plan_of(
            pool,
            "SELECT source_id FROM item_reference WHERE target_id = $1 \
             AND source_live_published LIMIT 1",
            one,
        )
        .await;
        assert!(
            uses_index(&probe, "item_reference_published"),
            "the published usage probe uses item_reference_published: {probe:#}"
        );
    });
}

// =============================================================================
// Leftovers
// =============================================================================

/// The cleanup every test here registers leaves no row of its items: the
/// rows go with the items.
#[test]
fn the_cleanup_leaves_no_row_of_the_tests_items() {
    run_test(async {
        let app = shared_app().await;
        let (target, source) = types(app, "leftover").await;
        let s = stage(app, "bg15bl").await;
        let (a, b) = targets(app, &target).await;
        let item = create(app, &source, two_references(a, b)).await;
        app.state
            .items()
            .update_in_stage(
                item.id,
                set_fields(json!({ "field_ref": b.to_string() })),
                s,
                &admin(),
            )
            .await
            .unwrap()
            .unwrap();
        let ids = [a, b, item.id];
        assert_eq!(rows_of(app, &ids).await.len(), 3);

        delete_items_of(&app.db, &source).await;
        delete_items_of(&app.db, &target).await;
        assert_eq!(
            rows_of(app, &ids).await,
            vec![],
            "no item_reference row of the test's items is left"
        );
    });
}
