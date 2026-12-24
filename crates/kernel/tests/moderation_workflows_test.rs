#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Configurable moderation workflows (B301).
//!
//! Before this, a moderated type's states and transitions were the three
//! compiled-in constants Draft, Published and Archived
//! (`content::moderation`), enforced by a database check that refused any
//! other value. A site could not add a review step: an editor approving a
//! draft before it reaches an approver, a legal sign-off stage, anything
//! beyond the shipped three states.
//!
//! States, transitions and a per-type assignment are now one site
//! configuration variable, `moderation.workflows`
//! (`content::moderation::ModerationWorkflow`), read the way the stage
//! workflow is (`docs/design/stage-workflow.md`): on each write, never
//! cached, validated at `config import`. The shipped `editorial` workflow is
//! exactly the old Draft/Published/Archived graph, so an existing site's
//! roles and items are unaffected; `content_moderation_test.rs` is the proof
//! and stays unchanged.
//!
//! This file drives a second, five-state workflow (`draft`, `in_review`,
//! `approved`, `published`, `archived`) end to end: config import, the write
//! path's transitions and forward revisions, a background status-only save
//! (what scheduled publishing sends), the item form, the moderated list, the
//! revision list, and `config import`'s validation. Every fixture (workflow
//! id, content type) is named uniquely per test and cleaned up on exit, so a
//! test here never disturbs another file's use of `editorial`, and the
//! shared `moderation.workflows` variable is merged into with an advisory
//! lock rather than replaced. `moderation.workflows` and the item_type table
//! are still site-wide, and `config import`'s own validation scans every
//! content type in the database, not just the one an import names, so (as in
//! `stage_workflow_test.rs`) every test in this file that uses the shared
//! database holds one lock for its whole run, serializing them against each
//! other. The config roundtrip test runs in scratch databases of its own and
//! does not take it.
//!
//! Setup mirrors `content_moderation_test.rs` (the item/user/create/moderate
//! helpers below are its pattern, parameterized by workflow id). The
//! config-import tests use `config_import_test.rs`'s `TempConfigDir` and
//! `ScratchDb` pattern directly: `stage_workflow_test.rs` sets its workflow
//! variable straight through `SiteConfig::set` rather than through `config
//! import`, so there was no existing "config import of a workflow variable"
//! call to copy; this file adds the first one.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, run_test, shared_app, test_ip_for};
use serde_json::json;
use sqlx::PgPool;
use trovato_kernel::content::WriteDenied;
use trovato_kernel::content::moderation;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, Item, UpdateItem};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

// ---------------------------------------------------------------------------
// Fixtures: a uniquely named workflow and content type per test
// ---------------------------------------------------------------------------

/// A unique suffix for names this test makes, so two tests (or two runs of
/// the suite against the same database) never collide.
fn unique() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

/// Serializes this file's shared-database tests, the same reason `stage_workflow_test.rs`
/// does: `moderation.workflows` and the item_type table are site-wide, and
/// `config import`'s own validation (`validate_moderation_workflows`) scans
/// every content type in the whole database, not just the one an import
/// names. Per-test unique workflow ids and type names keep two tests from
/// ever writing the same row, but they do not stop one test's `config
/// import` from reading a transient state another test's setup or teardown
/// is still in the middle of committing; holding one lock for the whole test
/// removes that window instead of chasing it statement by statement.
static SITE_WIDE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn site_wide() {
    common::hold_until_cleanup(SITE_WIDE.lock().await);
}

/// The advisory lock key serializing a read-modify-write of
/// `moderation.workflows`: several tests in this file add their own entry to
/// the one array the variable holds, and two concurrent read-modify-writes
/// would otherwise lose one of them.
const WORKFLOWS_MERGE_LOCK: i64 = 0x0B30_1000_0000_0001;

/// A five-state review workflow: `draft` (the default), `in_review`,
/// `approved`, `published` (the only published, default-revision state) and
/// `archived` (also a default-revision state, but not published). Five
/// transitions: create_draft (the self move at the default state that
/// creating an item is gated by), submit (also from published, which starts
/// a forward review), approve, publish and archive. There is no restore
/// transition: this is not a complete workflow, only one that exercises
/// every rule under test.
fn review_workflow_json(id: &str) -> serde_json::Value {
    json!({
        "id": id,
        "label": "Review",
        "default_state": "draft",
        "states": [
            {"id": "draft", "label": "Draft", "published": false, "default_revision": false},
            {"id": "in_review", "label": "In review", "published": false, "default_revision": false},
            {"id": "approved", "label": "Approved", "published": false, "default_revision": false},
            {"id": "published", "label": "Published", "published": true, "default_revision": true},
            {"id": "archived", "label": "Archived", "published": false, "default_revision": true},
        ],
        "transitions": [
            // A self-move at the default state: what an author holds to
            // create (and keep saving) a draft, the same role
            // `editorial`'s `create_new_draft` plays for the shipped
            // workflow (its `from` includes `draft` itself).
            {"id": "create_draft", "label": "Create Draft", "from": ["draft"], "to": "draft"},
            {"id": "submit", "label": "Submit", "from": ["draft", "published"], "to": "in_review"},
            {"id": "approve", "label": "Approve", "from": ["in_review"], "to": "approved"},
            {"id": "publish", "label": "Publish", "from": ["approved"], "to": "published"},
            {"id": "archive", "label": "Archive", "from": ["published"], "to": "archived"},
        ],
    })
}

/// Every workflow `moderation.workflows` currently stores, parsed values, in
/// no particular order.
async fn current_workflows(pool: &PgPool) -> Vec<serde_json::Value> {
    let current: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT value FROM site_config WHERE key = $1 AND tenant_id = '0193a5a0-0001-7000-8000-000000000001'")
            .bind(moderation::WORKFLOWS_KEY)
            .fetch_optional(pool)
            .await
            .expect("read moderation.workflows");
    current
        .and_then(|v| v.get("workflows").and_then(|w| w.as_array().cloned()))
        .unwrap_or_default()
}

/// Add or replace `workflow` (by its `id`) in the stored `moderation.workflows`
/// array, under an advisory lock, and remove it again when the test ends.
async fn merge_workflow(app: &TestApp, workflow: serde_json::Value) {
    let id = workflow["id"].as_str().expect("workflow id").to_string();
    let mut tx = app.db.begin().await.expect("begin workflow merge");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(WORKFLOWS_MERGE_LOCK)
        .execute(&mut *tx)
        .await
        .expect("take the workflow merge lock");
    let current: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT value FROM site_config WHERE key = $1 AND tenant_id = '0193a5a0-0001-7000-8000-000000000001'")
            .bind(moderation::WORKFLOWS_KEY)
            .fetch_optional(&mut *tx)
            .await
            .expect("read moderation.workflows");
    let mut workflows: Vec<serde_json::Value> = current
        .and_then(|v| v.get("workflows").and_then(|w| w.as_array().cloned()))
        .unwrap_or_default();
    workflows.retain(|w| w.get("id").and_then(|v| v.as_str()) != Some(id.as_str()));
    workflows.push(workflow);
    sqlx::query(
        "INSERT INTO site_config (key, value) VALUES ($1, $2) \
         ON CONFLICT (tenant_id, key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(moderation::WORKFLOWS_KEY)
    .bind(serde_json::json!({ "workflows": workflows }))
    .execute(&mut *tx)
    .await
    .expect("store moderation.workflows");
    tx.commit().await.expect("commit the workflow merge");
    forget_workflow_on_exit(app, id);
}

/// Remove workflow `id` from the stored `moderation.workflows` array when the
/// test ends, under the same advisory lock `merge_workflow` takes. The removal
/// is a read-modify-write of the one array every test here adds to: without
/// the lock it can read the array just before another process's merge commits
/// and then write it back without that merge's workflow, whose type then
/// falls back to the built-in editorial workflow mid-test.
fn forget_workflow_on_exit(app: &TestApp, id: String) {
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let Ok(mut tx) = pool.begin().await else {
            return;
        };
        let _ = sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(WORKFLOWS_MERGE_LOCK)
            .execute(&mut *tx)
            .await;
        let current: Option<serde_json::Value> =
            sqlx::query_scalar("SELECT value FROM site_config WHERE key = $1 AND tenant_id = '0193a5a0-0001-7000-8000-000000000001'")
                .bind(moderation::WORKFLOWS_KEY)
                .fetch_optional(&mut *tx)
                .await
                .unwrap_or(None);
        if let Some(current) = current {
            let mut workflows: Vec<serde_json::Value> = current
                .get("workflows")
                .and_then(|w| w.as_array().cloned())
                .unwrap_or_default();
            workflows.retain(|w| w.get("id").and_then(|v| v.as_str()) != Some(id.as_str()));
            let _ = sqlx::query("UPDATE site_config SET value = $2 WHERE key = $1 AND tenant_id = '0193a5a0-0001-7000-8000-000000000001'")
                .bind(moderation::WORKFLOWS_KEY)
                .bind(serde_json::json!({ "workflows": workflows }))
                .execute(&mut *tx)
                .await;
        }
        let _ = tx.commit().await;
    });
}

/// Hold the same advisory lock `merge_workflow` uses, for the duration of
/// `work`: a read-then-overwrite of `moderation.workflows` that goes through
/// `config import` rather than `merge_workflow` (a hand-built value that
/// embeds whatever is currently stored) still needs the lock, or a
/// concurrently running test's own merge or import can be read past and then
/// overwritten away.
///
/// `pg_advisory_xact_lock`, not a plain `pg_advisory_lock`, on purpose: `work`
/// contains the `expect`/`expect_err` that is the point of several of these
/// tests, so it can panic. A session-level lock taken on a bare connection
/// would stay held forever on a panic (the unlock statement after `work.await`
/// would never run, and nothing else ever frees a session-level lock early),
/// hanging every later test that waits on this same lock id. A transaction-
/// scoped lock does not have that failure mode: sqlx's `Transaction` queues a
/// rollback on drop even when it is dropped by an unwinding panic, which
/// releases the lock the next time the underlying connection is used, so one
/// failing test cannot wedge the rest of the binary.
async fn with_workflows_lock<T>(pool: &PgPool, work: impl std::future::Future<Output = T>) -> T {
    let mut tx = pool
        .begin()
        .await
        .expect("begin a transaction for the workflows lock");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(WORKFLOWS_MERGE_LOCK)
        .execute(&mut *tx)
        .await
        .expect("take the workflows lock");
    let result = work.await;
    tx.commit().await.expect("release the workflows lock");
    result
}

/// A moderated content type named `type_name`, assigned to workflow
/// `workflow_id`, removed (with its items) when the test ends.
async fn make_type(app: &TestApp, type_name: &str, workflow_id: &str) {
    let settings = json!({ "fields": [], "moderation": true, "moderation_workflow": workflow_id });
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, $1, '', true, 'Title', 'b301_test', $2) ON CONFLICT (type) DO NOTHING",
    )
    .bind(type_name)
    .bind(&settings)
    .execute(&app.db)
    .await
    .expect("insert content type");
    app.state
        .content_types()
        .replace(type_name, type_name, None, settings)
        .await
        .ok();
    app.cleanup_content_type_on_exit(type_name);
}

/// A fresh, isolated review workflow and content type: `merge_workflow` plus
/// `make_type`, both cleaned up on exit. Returns `(type_name, workflow_id)`.
async fn setup(app: &TestApp, label: &str) -> (String, String) {
    let suffix = format!("{label}_{}", unique());
    let workflow_id = format!("review_{suffix}");
    let type_name = format!("b301_{suffix}");
    merge_workflow(app, review_workflow_json(&workflow_id)).await;
    make_type(app, &type_name, &workflow_id).await;
    (type_name, workflow_id)
}

/// The permission a transition of workflow `workflow_id` is gated by.
fn perm(workflow_id: &str, transition_id: &str) -> String {
    format!("use {workflow_id} transition {transition_id}")
}

// ---------------------------------------------------------------------------
// People and items (content_moderation_test.rs's pattern)
// ---------------------------------------------------------------------------

fn user(id: Uuid, permissions: &[String]) -> UserContext {
    UserContext::authenticated(id, permissions.to_vec())
}

/// A real user holding `permissions`, as the service sees them.
async fn real(app: &TestApp, prefix: &str, permissions: &[String]) -> UserContext {
    let refs: Vec<&str> = permissions.iter().map(String::as_str).collect();
    let (id, _) = common::user_holding(app, prefix, &refs).await;
    user(id, permissions)
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec![])
}

const ALL_TRANSITIONS: &[&str] = &["create_draft", "submit", "approve", "publish", "archive"];

/// The `system` account, holding the `system` role's grants and the permission to
/// use each transition of workflow `workflow`: a transition is gated by the role
/// like any other permission, so a site that schedules publishing grants it.
async fn background(app: &TestApp, workflow: &str, transitions: &[&str]) -> UserContext {
    let mut system = common::system_context(&app.db).await;
    for transition in transitions {
        system.permissions.push(perm(workflow, transition));
    }
    system
}

fn anonymous() -> UserContext {
    let mut visitor = UserContext::anonymous();
    visitor.permissions = vec!["access content".to_string()];
    visitor
}

fn forget(app: &TestApp, id: Uuid) {
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
}

fn new_item(item_type: &str, title: &str, author: &UserContext) -> CreateItem {
    CreateItem {
        item_type: item_type.to_string(),
        title: title.to_string(),
        author_id: author.id,
        status: None,
        promote: None,
        sticky: None,
        fields: Some(serde_json::json!({})),
        stage_id: Some(LIVE_STAGE_ID),
        language: Some("en".to_string()),
        log: None,
    }
}

fn edit(title: Option<&str>) -> UpdateItem {
    UpdateItem {
        title: title.map(str::to_string),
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

async fn create(
    app: &TestApp,
    item_type: &str,
    title: &str,
    by: &UserContext,
    state: Option<&str>,
) -> anyhow::Result<Item> {
    let item = app
        .state
        .items()
        .create_moderated(new_item(item_type, title, by), None, state, by)
        .await?;
    forget(app, item.id);
    Ok(item)
}

async fn moderate(
    app: &TestApp,
    id: Uuid,
    by: &UserContext,
    title: Option<&str>,
    state: Option<&str>,
) -> anyhow::Result<Item> {
    app.state.items().invalidate(id);
    Ok(app
        .state
        .items()
        .update_moderated(id, edit(title), state, by)
        .await?
        .expect("the item"))
}

/// The item row: its title and published status, as visitors get them.
async fn row(app: &TestApp, id: Uuid) -> (String, i16) {
    sqlx::query_as("SELECT title, status FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// The latest revision's title and state.
async fn latest(app: &TestApp, id: Uuid) -> (String, Option<String>) {
    sqlx::query_as(
        "SELECT title, moderation_state FROM item_revision WHERE item_id = $1 \
         ORDER BY created DESC, id DESC LIMIT 1",
    )
    .bind(id)
    .fetch_one(&app.db)
    .await
    .unwrap()
}

fn refused(result: anyhow::Result<Item>, from: &str, to: &str) {
    let error = result.expect_err("the transition should be refused");
    assert_eq!(
        error.downcast_ref::<WriteDenied>(),
        Some(&WriteDenied::Transition {
            from: from.to_string(),
            to: to.to_string()
        }),
        "{error}"
    );
}

async fn visible_to_anonymous(app: &TestApp, id: Uuid) -> bool {
    app.state.items().invalidate(id);
    let item = app.state.items().load(id).await.unwrap().unwrap();
    app.state
        .items()
        .check_access(&item, "view", &anonymous())
        .await
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// (a) Config import of a workflow and a type that uses it
// ---------------------------------------------------------------------------

/// A directory of hand-written config files, removed on drop
/// (`config_import_test.rs`'s pattern).
struct TempConfigDir(std::path::PathBuf);

impl TempConfigDir {
    fn new(label: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("trovato_modwf_{label}_{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn write(&self, filename: &str, contents: &str) {
        std::fs::write(self.0.join(filename), contents).unwrap();
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TempConfigDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// `moderation.workflows` as YAML, with `extra` workflows beside a five-state
/// `review_<suffix>` one.
fn workflows_yaml(workflow_id: &str, extra: &[serde_json::Value]) -> String {
    let mut workflows: Vec<serde_json::Value> = extra.to_vec();
    workflows.push(review_workflow_json(workflow_id));
    serde_yml::to_string(&json!({
        "key": moderation::WORKFLOWS_KEY,
        "value": { "workflows": workflows },
    }))
    .expect("serialize the variable")
}

fn item_type_yaml(type_name: &str, workflow_id: &str) -> String {
    format!(
        "type: {type_name}\n\
         label: {type_name}\n\
         description: a B301 test fixture\n\
         has_title: true\n\
         title_label: Title\n\
         plugin: core\n\
         settings:\n\
         \x20\x20fields: []\n\
         \x20\x20moderation: true\n\
         \x20\x20moderation_workflow: {workflow_id}\n"
    )
}

/// Importing a five-state `review` workflow and a type assigned to it
/// succeeds, and a new item of that type starts in the workflow's default
/// state (`draft`), not the shipped `editorial`'s.
#[test]
fn importing_a_workflow_and_a_type_that_uses_it_succeeds() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let suffix = unique();
        let workflow_id = format!("review_import_{suffix}");
        let type_name = format!("b301_import_{suffix}");
        app.cleanup_content_type_on_exit(&type_name);
        // The workflow entry this import adds is removed again on exit, same
        // as `merge_workflow`'s cleanup, so a failed import (nothing written)
        // and a succeeding one (this cleanup) both leave the variable as they
        // found it.
        forget_workflow_on_exit(app, workflow_id.clone());

        let dir = TempConfigDir::new("import_ok");
        with_workflows_lock(&app.db, async {
            let existing = current_workflows(&app.db).await;
            dir.write(
                &format!("variable.moderation_workflows_{suffix}.yml"),
                &workflows_yaml(&workflow_id, &existing),
            );
            dir.write(
                &format!("item_type.{type_name}.yml"),
                &item_type_yaml(&type_name, &workflow_id),
            );

            trovato_kernel::config_storage::yaml::import_config(
                app.config_storage().as_ref(),
                &app.db,
                dir.path(),
                false,
            )
            .await
            .expect("importing a valid workflow and type must succeed");
        })
        .await;

        let author = real(app, "b301imp", &[perm(&workflow_id, "create_draft")]).await;
        let item = create(app, &type_name, "Fresh import item", &author, None)
            .await
            .expect("create an item of the imported type");
        assert_eq!(
            latest(app, item.id).await.1.as_deref(),
            Some("draft"),
            "a new item starts in the workflow's default state"
        );
    });
}

// ---------------------------------------------------------------------------
// (b) Permissions gate each transition; publishing makes the item visible
// ---------------------------------------------------------------------------

#[test]
fn permissions_gate_each_transition_and_publishing_makes_it_visible() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let (ty, wf) = setup(app, "perm").await;
        let submitter = real(
            app,
            "b301sub",
            &[
                "edit own content".to_string(),
                perm(&wf, "create_draft"),
                perm(&wf, "submit"),
            ],
        )
        .await;
        let approver = real(
            app,
            "b301app",
            &["edit any content".to_string(), perm(&wf, "approve")],
        )
        .await;
        let publisher = real(
            app,
            "b301pub",
            &["edit any content".to_string(), perm(&wf, "publish")],
        )
        .await;

        let item = create(app, &ty, "Permission probe", &submitter, None)
            .await
            .expect("create in draft");
        assert_eq!(latest(app, item.id).await.1.as_deref(), Some("draft"));

        // The submitter moves draft -> in_review.
        moderate(app, item.id, &submitter, None, Some("in_review"))
            .await
            .expect("submit");
        assert_eq!(latest(app, item.id).await.1.as_deref(), Some("in_review"));

        // The same user is refused in_review -> approved.
        refused(
            moderate(app, item.id, &submitter, None, Some("approved")).await,
            "in_review",
            "approved",
        );

        // A holder of the approve permission makes that move.
        moderate(app, item.id, &approver, None, Some("approved"))
            .await
            .expect("approve");
        assert_eq!(latest(app, item.id).await.1.as_deref(), Some("approved"));

        // A holder of the publish permission publishes from approved: the
        // item row is published, and an anonymous visitor can view it.
        moderate(app, item.id, &publisher, None, Some("published"))
            .await
            .expect("publish");
        assert_eq!(row(app, item.id).await.1, 1);
        assert!(visible_to_anonymous(app, item.id).await);
    });
}

// ---------------------------------------------------------------------------
// (c) A forward revision on a non-default-revision state
// ---------------------------------------------------------------------------

#[test]
fn a_save_into_in_review_over_a_published_item_is_a_forward_revision() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let (ty, _wf) = setup(app, "fwd").await;
        let author = real(app, "b301fwd", &[perm(&_wf, "create_draft")]).await;
        let item = create(app, &ty, "Published original", &author, None)
            .await
            .expect("create");
        moderate(app, item.id, &admin(), None, Some("in_review"))
            .await
            .expect("submit (admin bypass)");
        moderate(app, item.id, &admin(), None, Some("approved"))
            .await
            .expect("approve (admin bypass)");
        moderate(app, item.id, &admin(), None, Some("published"))
            .await
            .expect("publish (admin bypass)");
        assert_eq!(
            row(app, item.id).await,
            ("Published original".to_string(), 1)
        );

        // A save into in_review over the published item: a forward revision.
        let returned = moderate(
            app,
            item.id,
            &admin(),
            Some("Draft edit"),
            Some("in_review"),
        )
        .await
        .expect("forward revision");
        assert_eq!(
            returned.title, "Published original",
            "the service returns what visitors see"
        );
        assert_eq!(
            row(app, item.id).await,
            ("Published original".to_string(), 1),
            "the item row stays the published version"
        );
        assert_eq!(
            latest(app, item.id).await,
            ("Draft edit".to_string(), Some("in_review".to_string()))
        );
        assert!(
            visible_to_anonymous(app, item.id).await,
            "anonymous still sees the published version"
        );
    });
}

// ---------------------------------------------------------------------------
// (d) A background status-only save (scheduled publishing)
// ---------------------------------------------------------------------------

#[test]
fn a_background_status_save_publishes_from_approved_and_is_refused_from_draft() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let (ty, _wf) = setup(app, "bg").await;
        let author = real(app, "b301bg", &[perm(&_wf, "create_draft")]).await;

        // Approved -> published by a background status: 1 save.
        let item = create(app, &ty, "Background probe", &author, None)
            .await
            .expect("create");
        moderate(app, item.id, &admin(), None, Some("in_review"))
            .await
            .expect("submit");
        moderate(app, item.id, &admin(), None, Some("approved"))
            .await
            .expect("approve");
        let mut publish = edit(None);
        publish.status = Some(1);
        app.state.items().invalidate(item.id);
        let published = app
            .state
            .items()
            .update_moderated(
                item.id,
                publish,
                None,
                &background(app, &_wf, ALL_TRANSITIONS).await,
            )
            .await
            .expect("background publish")
            .expect("the item");
        assert_eq!(published.status, 1);
        assert_eq!(row(app, item.id).await.1, 1);
        assert_eq!(latest(app, item.id).await.1.as_deref(), Some("published"));

        // A draft has no draft -> published transition: refused even to the
        // background principal, which holds the permission to use every
        // transition, but the workflow's own graph still has no such edge.
        let item2 = create(app, &ty, "Background draft probe", &author, None)
            .await
            .expect("create");
        let mut publish2 = edit(None);
        publish2.status = Some(1);
        app.state.items().invalidate(item2.id);
        let result = app
            .state
            .items()
            .update_moderated(
                item2.id,
                publish2,
                None,
                &background(app, &_wf, ALL_TRANSITIONS).await,
            )
            .await;
        refused(result.map(|i| i.unwrap()), "draft", "published");
    });
}

// ---------------------------------------------------------------------------
// (e) The item form, the moderated list and the revision list
// ---------------------------------------------------------------------------

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), common::GRID_BODY_CAP)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

async fn get(app: &TestApp, cookies: &str, uri: &str, ip: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(uri)
                .header("x-forwarded-for", ip)
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, body_string(response).await)
}

/// The `option` labels of the `moderation_state` select on `html`.
fn moderation_option_labels(html: &str) -> Vec<String> {
    select_option_labels(html, "moderation_state")
}

/// The `option` labels of the select named `select_name` on `html`.
fn select_option_labels(html: &str, select_name: &str) -> Vec<String> {
    let needle = format!(r#"name="{select_name}""#);
    let Some(at) = html.find(&needle) else {
        return Vec::new();
    };
    let end = at + html[at..].find("</select>").unwrap();
    html[at..end]
        .split("<option")
        .skip(1)
        .filter_map(|o| {
            let gt = o.find('>')? + 1;
            let close = o[gt..].find("</option>")?;
            Some(o[gt..gt + close].trim().to_string())
        })
        .collect()
}

/// The value of the `<option selected>` of the select named `select_name` on
/// `html`.
fn selected_option(html: &str, select_name: &str) -> Option<String> {
    let needle = format!(r#"name="{select_name}""#);
    let start = html.find(&needle)?;
    let end = start + html[start..].find("</select>")?;
    let scope = &html[start..end];
    let at = scope.find(" selected>")?;
    let tag_start = scope[..at].rfind("<option value=\"")? + "<option value=\"".len();
    let tag_end = tag_start + scope[tag_start..].find('"')?;
    Some(scope[tag_start..tag_end].to_string())
}

/// The content type form's workflow select shows the type's stored
/// `moderation_workflow`, not always the first option (`editorial`): the edit
/// handler must read it from the type's settings, the same way it already
/// reads every other switch and setting.
#[test]
fn the_content_type_form_shows_the_stored_workflow_selected() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let (ty, wf) = setup(app, "cttype").await;
        let ip = test_ip_for("b301cttype");
        let (_, admin_cookies) =
            common::user_holding(app, "b301cttypeadmin", &["administer site"]).await;

        let (status, html) = get(
            app,
            &admin_cookies,
            &format!("/admin/structure/types/{ty}/edit"),
            &ip,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert_eq!(
            selected_option(&html, "moderation_workflow").as_deref(),
            Some(wf.as_str()),
            "the edit form must show the type's own workflow selected, not editorial's default"
        );
    });
}

#[test]
fn the_item_form_offers_exactly_the_reachable_states_by_label() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let (ty, wf) = setup(app, "form").await;
        let ip = test_ip_for("b301form");
        let author = real(app, "b301formau", &[perm(&wf, "create_draft")]).await;
        let approve_permission = perm(&wf, "approve");
        let (_, approver_cookies) = common::user_holding(
            app,
            "b301formap",
            &[approve_permission.as_str(), "edit any content"],
        )
        .await;

        let item = create(app, &ty, "Form probe", &author, None)
            .await
            .expect("create");
        moderate(app, item.id, &admin(), None, Some("in_review"))
            .await
            .expect("submit");

        let edit_path = format!("/admin/content/{}/edit", item.id);
        let (status, html) = get(app, &approver_cookies, &edit_path, &ip).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert_eq!(
            moderation_option_labels(&html),
            vec!["Approved".to_string()],
            "exactly the one state this approver may reach"
        );
    });
}

#[test]
fn the_moderated_list_and_revision_list_show_the_workflows_labels() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let (ty, _wf) = setup(app, "list").await;
        // A second moderated type on the shipped workflow, so two workflows are
        // in use whatever else this database holds.
        make_type(app, &format!("b301_ed_{}", unique()), "editorial").await;
        let ip = test_ip_for("b301list");
        let author = real(app, "b301listau", &[perm(&_wf, "create_draft")]).await;
        let (_, reviewer_cookies) = common::user_holding(
            app,
            "b301listrv",
            &[
                "edit any content",
                "view any content",
                "view latest version",
            ],
        )
        .await;

        let item = create(app, &ty, "List probe", &author, None)
            .await
            .expect("create");
        moderate(app, item.id, &admin(), None, Some("in_review"))
            .await
            .expect("submit");

        let (status, html) = get(
            app,
            &reviewer_cookies,
            "/admin/content/moderated?state=in_review",
            &ip,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(html.contains("List probe"), "the item is listed");
        assert!(html.contains("In review"), "the filter's current state");

        let (status, html) = get(app, &reviewer_cookies, "/admin/content/moderated", &ip).await;
        assert_eq!(status, StatusCode::OK);
        // Two workflows are in use (the type above and the editorial
        // one made for this test), so the filter must label each
        // option "Workflow: State" rather than the bare state label, which
        // the two workflows could otherwise mean differently.
        let state_filter_labels = select_option_labels(&html, "state");
        assert!(
            state_filter_labels.iter().any(|l| l == "Review: In review"),
            "the unfiltered filter offers 'Review: In review', got {state_filter_labels:?}"
        );
        assert!(
            state_filter_labels.iter().any(|l| l == "Review: Approved"),
            "the unfiltered filter offers 'Review: Approved', got {state_filter_labels:?}"
        );

        let revisions_path = format!("/item/{}/revisions", item.id);
        let (status, html) = get(app, &reviewer_cookies, &revisions_path, &ip).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(
            html.contains("In review"),
            "the revision list shows the workflow's label"
        );
    });
}

// ---------------------------------------------------------------------------
// (f) Config export then import into a clean database
// ---------------------------------------------------------------------------

#[test]
fn config_export_then_import_into_a_clean_database_keeps_the_workflow_and_assignment() {
    // No `site_wide()` and no shared app: the whole roundtrip runs in two
    // scratch databases of its own, so it reads and writes nothing the other
    // tests share. Holding the file lock through its two migrations (about
    // 4 s) made the tests queued behind it wait, and each is charged that wait.
    run_test(async {
        let suffix = unique();
        let workflow_id = format!("review_roundtrip_{suffix}");
        let type_name = format!("b301_roundtrip_{suffix}");

        let dir = TempConfigDir::new("roundtrip_in");
        dir.write(
            &format!("variable.moderation_workflows_{suffix}.yml"),
            &workflows_yaml(&workflow_id, &[]),
        );
        dir.write(
            &format!("item_type.{type_name}.yml"),
            &item_type_yaml(&type_name, &workflow_id),
        );

        let source = trovato_test_utils::ScratchDb::create(&format!("modwf_src_{suffix}")).await;
        trovato_kernel::db::run_migrations(source.pool())
            .await
            .expect("migrate the source database");
        let source_storage =
            trovato_kernel::config_storage::DirectConfigStorage::new(source.pool().clone());
        trovato_kernel::config_storage::yaml::import_config(
            &source_storage,
            source.pool(),
            dir.path(),
            false,
        )
        .await
        .expect("import into the source database");

        let export_dir = TempConfigDir::new("roundtrip_export");
        trovato_kernel::config_storage::yaml::export_config(
            &source_storage,
            source.pool(),
            export_dir.path(),
            false,
        )
        .await
        .expect("export the source database");

        let target = trovato_test_utils::ScratchDb::create(&format!("modwf_tgt_{suffix}")).await;
        trovato_kernel::db::run_migrations(target.pool())
            .await
            .expect("migrate the target database");
        let target_storage =
            trovato_kernel::config_storage::DirectConfigStorage::new(target.pool().clone());
        trovato_kernel::config_storage::yaml::import_config(
            &target_storage,
            target.pool(),
            export_dir.path(),
            false,
        )
        .await
        .expect("import the export into a clean database");

        let value: serde_json::Value =
            sqlx::query_scalar("SELECT value FROM site_config WHERE key = $1 AND tenant_id = '0193a5a0-0001-7000-8000-000000000001'")
                .bind(moderation::WORKFLOWS_KEY)
                .fetch_one(target.pool())
                .await
                .expect("the workflows variable landed");
        let workflows = moderation::parse_workflows(&value).expect("parses as workflows");
        let original = review_workflow_json(&workflow_id);
        let kept = workflows
            .iter()
            .find(|w| w.id == workflow_id)
            .unwrap_or_else(|| panic!("the workflow survived the roundtrip: {value}"));
        assert_eq!(
            serde_json::to_value(kept).expect("serialize"),
            serde_json::to_value(
                moderation::parse_workflows(&json!({ "workflows": [original] })).expect("parse")[0]
                    .clone()
            )
            .expect("serialize"),
            "the workflow came through the roundtrip unchanged"
        );

        let settings: serde_json::Value =
            sqlx::query_scalar("SELECT settings FROM item_type WHERE type = $1")
                .bind(&type_name)
                .fetch_one(target.pool())
                .await
                .expect("the type landed");
        assert_eq!(
            settings.get("moderation_workflow").and_then(|v| v.as_str()),
            Some(workflow_id.as_str()),
            "the type's workflow assignment survived the roundtrip"
        );
    });
}

// ---------------------------------------------------------------------------
// (g) config import refuses a broken moderation.workflows value
// ---------------------------------------------------------------------------

async fn import_fails(app: &TestApp, dir: &TempConfigDir) -> String {
    let err = trovato_kernel::config_storage::yaml::import_config(
        app.config_storage().as_ref(),
        &app.db,
        dir.path(),
        false,
    )
    .await
    .expect_err("the import must fail");
    let failed = err
        .downcast_ref::<trovato_kernel::config_storage::yaml::ConfigImportFailed>()
        .expect("a ConfigImportFailed");
    failed
        .failures
        .iter()
        .map(|f| f.error.clone())
        .collect::<Vec<_>>()
        .join("; ")
}

#[test]
fn config_import_refuses_an_unknown_state_in_a_transition() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let id = format!("bad_transition_{}", unique());
        let dir = TempConfigDir::new("bad_transition");
        let value = json!({
            "key": moderation::WORKFLOWS_KEY,
            "value": { "workflows": [{
                "id": id, "label": "Bad", "default_state": "draft",
                "states": [
                    {"id": "draft", "label": "Draft", "published": false, "default_revision": false},
                    {"id": "published", "label": "Published", "published": true, "default_revision": true},
                ],
                "transitions": [
                    {"id": "publish", "label": "Publish", "from": ["nope"], "to": "published"},
                ],
            }]},
        });
        dir.write(
            "variable.bad_transition.yml",
            &serde_yml::to_string(&value).unwrap(),
        );
        let message = import_fails(app, &dir).await;
        assert!(message.contains("'nope'"), "{message}");
    });
}

#[test]
fn config_import_refuses_a_workflow_with_no_published_state() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let id = format!("no_published_{}", unique());
        let dir = TempConfigDir::new("no_published");
        let value = json!({
            "key": moderation::WORKFLOWS_KEY,
            "value": { "workflows": [{
                "id": id, "label": "Bad", "default_state": "draft",
                "states": [
                    {"id": "draft", "label": "Draft", "published": false, "default_revision": false},
                ],
                "transitions": [],
            }]},
        });
        dir.write(
            "variable.no_published.yml",
            &serde_yml::to_string(&value).unwrap(),
        );
        let message = import_fails(app, &dir).await;
        assert!(message.contains("published state"), "{message}");
    });
}

#[test]
fn config_import_refuses_a_default_state_that_is_not_a_state() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let id = format!("bad_default_{}", unique());
        let dir = TempConfigDir::new("bad_default");
        let value = json!({
            "key": moderation::WORKFLOWS_KEY,
            "value": { "workflows": [{
                "id": id, "label": "Bad", "default_state": "missing",
                "states": [
                    {"id": "draft", "label": "Draft", "published": false, "default_revision": false},
                    {"id": "published", "label": "Published", "published": true, "default_revision": true},
                ],
                "transitions": [],
            }]},
        });
        dir.write(
            "variable.bad_default.yml",
            &serde_yml::to_string(&value).unwrap(),
        );
        let message = import_fails(app, &dir).await;
        assert!(message.contains("default_state"), "{message}");
    });
}

#[test]
fn config_import_refuses_a_state_id_that_is_too_long_or_not_machine_name_shaped() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let id = format!("bad_state_id_{}", unique());
        let dir = TempConfigDir::new("bad_state_id");
        let too_long = "a".repeat(33);
        let value = json!({
            "key": moderation::WORKFLOWS_KEY,
            "value": { "workflows": [{
                "id": id, "label": "Bad", "default_state": too_long,
                "states": [
                    {"id": too_long, "label": "Too long", "published": true, "default_revision": true},
                ],
                "transitions": [],
            }]},
        });
        dir.write(
            "variable.bad_state_id.yml",
            &serde_yml::to_string(&value).unwrap(),
        );
        let message = import_fails(app, &dir).await;
        assert!(message.contains("^[a-z][a-z0-9_]*$"), "{message}");
    });
}

#[test]
fn config_import_refuses_a_type_naming_an_unknown_workflow() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let type_name = format!("b301_unknown_wf_{}", unique());
        app.cleanup_content_type_on_exit(&type_name);
        let dir = TempConfigDir::new("unknown_workflow");
        dir.write(
            &format!("item_type.{type_name}.yml"),
            &item_type_yaml(&type_name, "no_such_workflow_at_all"),
        );
        let message = import_fails(app, &dir).await;
        assert!(message.contains("no_such_workflow_at_all"), "{message}");
    });
}

#[test]
fn config_import_refuses_the_same_state_id_with_different_flags_in_two_workflows() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let suffix = unique();
        let dir = TempConfigDir::new("conflicting_flags");
        let value = json!({
            "key": moderation::WORKFLOWS_KEY,
            "value": { "workflows": [
                {
                    "id": format!("a_{suffix}"), "label": "A", "default_state": "draft",
                    "states": [
                        {"id": "draft", "label": "Draft", "published": false, "default_revision": false},
                        {"id": "published", "label": "Published", "published": true, "default_revision": true},
                    ],
                    "transitions": [],
                },
                {
                    "id": format!("b_{suffix}"), "label": "B", "default_state": "draft",
                    "states": [
                        {"id": "draft", "label": "Draft", "published": true, "default_revision": true},
                    ],
                    "transitions": [],
                },
            ]},
        });
        dir.write(
            "variable.conflicting_flags.yml",
            &serde_yml::to_string(&value).unwrap(),
        );
        let message = import_fails(app, &dir).await;
        assert!(message.contains("differently"), "{message}");
    });
}

#[test]
fn config_import_refuses_a_workflow_change_that_orphans_a_stored_revision() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let (ty, wf) = setup(app, "orphan").await;
        let author = real(app, "b301orph", &[perm(&wf, "create_draft")]).await;
        let item = create(app, &ty, "Orphan probe", &author, None)
            .await
            .expect("create");
        moderate(app, item.id, &admin(), None, Some("in_review"))
            .await
            .expect("submit");
        moderate(app, item.id, &admin(), None, Some("approved"))
            .await
            .expect("approve");
        assert_eq!(latest(app, item.id).await.1.as_deref(), Some("approved"));

        // Replace the workflow, keeping every other stored workflow intact,
        // with a version that has dropped the `approved` state.
        let dir = TempConfigDir::new("orphan");
        let message = with_workflows_lock(&app.db, async {
            let mut workflows = current_workflows(&app.db).await;
            for w in &mut workflows {
                if w.get("id").and_then(|v| v.as_str()) == Some(wf.as_str())
                    && let Some(states) = w.get_mut("states").and_then(|s| s.as_array_mut())
                {
                    states.retain(|s| s.get("id").and_then(|v| v.as_str()) != Some("approved"));
                }
                if w.get("id").and_then(|v| v.as_str()) == Some(wf.as_str())
                    && let Some(transitions) =
                        w.get_mut("transitions").and_then(|t| t.as_array_mut())
                {
                    transitions.retain(|t| {
                        t.get("to").and_then(|v| v.as_str()) != Some("approved")
                            && !t
                                .get("from")
                                .and_then(|f| f.as_array())
                                .is_some_and(|f| f.iter().any(|v| v.as_str() == Some("approved")))
                    });
                }
            }
            dir.write(
                "variable.orphan.yml",
                &serde_yml::to_string(&json!({
                    "key": moderation::WORKFLOWS_KEY,
                    "value": { "workflows": workflows },
                }))
                .unwrap(),
            );
            import_fails(app, &dir).await
        })
        .await;
        assert!(
            message.contains("approved") && message.contains("stored revision"),
            "{message}"
        );
    });
}

// ---------------------------------------------------------------------------
// (h) A role file granting a derived permission
// ---------------------------------------------------------------------------

#[test]
fn config_import_of_a_role_granting_a_derived_permission_lists_it_on_the_grid() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let (_, wf) = setup(app, "role").await;
        let permission = perm(&wf, "approve");
        let role_name = format!("b301_role_{}", unique());
        let role_id = Uuid::now_v7();
        common::track_test_role(&app.db, role_id);

        let dir = TempConfigDir::new("role_import");
        dir.write(
            &format!("role.{role_id}.yml"),
            &format!(
                "id: {role_id}\nname: {role_name}\ncreated: \"2026-01-01T00:00:00Z\"\npermissions:\n- {permission}\n"
            ),
        );
        trovato_kernel::config_storage::yaml::import_config(
            app.config_storage().as_ref(),
            &app.db,
            dir.path(),
            false,
        )
        .await
        .expect("importing a role granting a workflow transition must succeed");

        let granted: Vec<String> =
            sqlx::query_scalar("SELECT permission FROM role_permissions WHERE role_id = $1")
                .bind(role_id)
                .fetch_all(&app.db)
                .await
                .expect("read the role's permissions");
        assert!(granted.contains(&permission), "{granted:?}");

        let (_, admin_cookies) =
            common::user_holding(app, "b301roleadmin", &["administer users"]).await;
        let ip = test_ip_for("b301role");
        let (status, html) = get(app, &admin_cookies, "/admin/people/permissions", &ip).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(
            html.contains(&permission),
            "the grid lists the derived permission '{permission}'"
        );
    });
}

// ---------------------------------------------------------------------------
// (i) A stage move together with a forward draft, on the default workflow
// ---------------------------------------------------------------------------

#[test]
fn a_stage_move_with_a_forward_draft_is_refused_on_the_default_workflow() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let type_name = format!("b301_editorial_{}", unique());
        app.cleanup_content_type_on_exit(&type_name);
        let settings = json!({ "fields": [], "moderation": true });
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
             VALUES ($1, $1, '', true, 'Title', 'b301_test', $2) ON CONFLICT (type) DO NOTHING",
        )
        .bind(&type_name)
        .bind(&settings)
        .execute(&app.db)
        .await
        .unwrap();
        app.state
            .content_types()
            .replace(&type_name, &type_name, None, settings)
            .await
            .ok();

        let other_stage = common::create_test_stage(app, "b301stagemv").await;
        let author = real(
            app,
            "b301stagemv",
            &["use editorial transition create_new_draft".to_string()],
        )
        .await;
        {
            let pool = app.db.clone();
            common::defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM url_alias WHERE stage_id = $1")
                    .bind(other_stage)
                    .execute(&pool)
                    .await;
                let _ = sqlx::query("DELETE FROM menu_link WHERE stage_id = $1")
                    .bind(other_stage)
                    .execute(&pool)
                    .await;
                let _ = sqlx::query("DELETE FROM item WHERE stage_id = $1")
                    .bind(other_stage)
                    .execute(&pool)
                    .await;
                let _ = sqlx::query("DELETE FROM stage_config WHERE tag_id = $1")
                    .bind(other_stage)
                    .execute(&pool)
                    .await;
                let _ = sqlx::query("DELETE FROM category_tag WHERE id = $1")
                    .bind(other_stage)
                    .execute(&pool)
                    .await;
            });
        }
        let item = create(app, &type_name, "Stage move probe", &author, None)
            .await
            .expect("create");
        moderate(app, item.id, &admin(), None, Some("published"))
            .await
            .expect("publish (admin bypass)");

        let mut input = edit(Some("Draft over published"));
        input.stage_id = Some(other_stage);
        app.state.items().invalidate(item.id);
        let result = app
            .state
            .items()
            .update_moderated(item.id, input, Some("draft"), &admin())
            .await;
        let error = result.expect_err("a stage move with a forward draft must be refused");
        assert_eq!(
            error.downcast_ref::<WriteDenied>(),
            Some(&WriteDenied::ForwardWithMove),
            "{error}"
        );
        assert!(
            error.to_string().contains("separately"),
            "the message says to save the move separately: {error}"
        );
        // The item did not move: nothing was written.
        let stage_id: Uuid = sqlx::query_scalar("SELECT stage_id FROM item WHERE id = $1")
            .bind(item.id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(stage_id, LIVE_STAGE_ID, "the item did not move");
    });
}

// ---------------------------------------------------------------------------
// Edge cases of the status mapping, the list and the import
// ---------------------------------------------------------------------------

/// A two state workflow whose published state is not called `published`.
fn live_workflow_json(id: &str) -> serde_json::Value {
    json!({
        "id": id,
        "label": "Live",
        "default_state": "draft",
        "states": [
            {"id": "draft", "label": "Draft", "published": false, "default_revision": false},
            {"id": "live", "label": "Live", "published": true, "default_revision": true},
        ],
        "transitions": [
            {"id": "create_draft", "label": "Create Draft", "from": ["draft"], "to": "draft"},
            {"id": "go_live", "label": "Go live", "from": ["draft"], "to": "live"},
            {"id": "unpublish", "label": "Unpublish", "from": ["live"], "to": "draft"},
        ],
    })
}

#[test]
fn a_status_zero_save_falls_back_to_the_default_state_when_no_archive_is_reachable() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let wf = format!("nr_{}", unique());
        let ty = format!("b301_nr_{}", unique());
        let mut workflow = live_workflow_json(&wf);
        workflow["states"]
            .as_array_mut()
            .unwrap()
            .push(json!({"id": "archived", "label": "Archived", "published": false, "default_revision": true}));
        let transitions = workflow["transitions"].as_array_mut().unwrap();
        transitions.push(
            json!({"id": "restore", "label": "Restore", "from": ["archived"], "to": "draft"}),
        );
        // A state nothing leads to is no valid workflow (B403): this one is
        // reached from a draft, and still not from Live.
        transitions
            .push(json!({"id": "shelve", "label": "Shelve", "from": ["draft"], "to": "archived"}));
        merge_workflow(app, workflow).await;
        make_type(app, &ty, &wf).await;

        let item = create(app, &ty, "No archive", &admin(), None)
            .await
            .expect("create");
        moderate(app, item.id, &admin(), None, Some("live"))
            .await
            .expect("publish");
        let mut unpublish = edit(None);
        unpublish.status = Some(0);
        app.state.items().invalidate(item.id);
        app.state
            .items()
            .update_moderated(
                item.id,
                unpublish,
                None,
                &background(app, &wf, &["create_draft", "go_live", "unpublish"]).await,
            )
            .await
            .expect("the reachable default state is used, not the unreachable archive");
        assert_eq!(latest(app, item.id).await.1.as_deref(), Some("draft"));
    });
}

#[test]
fn the_moderated_list_reads_a_legacy_revision_by_its_workflow() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let wf = format!("lv_{}", unique());
        let ty = format!("b301_lv_{}", unique());
        merge_workflow(app, live_workflow_json(&wf)).await;
        make_type(app, &ty, &wf).await;

        let item = create(app, &ty, "Legacy live", &admin(), None)
            .await
            .expect("create");
        moderate(app, item.id, &admin(), None, Some("live"))
            .await
            .expect("publish");
        // A newer published revision from before the type was moderated holds
        // no state.
        sqlx::query(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log) \
             SELECT gen_random_uuid(), item_id, author_id, title, 1, fields, created + 5, 'legacy' \
             FROM item_revision WHERE item_id = $1 ORDER BY created DESC LIMIT 1",
        )
            .bind(item.id)
            .execute(&app.db)
            .await
            .unwrap();

        let pairs = app
            .state
            .items()
            .moderation_type_workflows()
            .await
            .expect("workflows");
        let rows = Item::list_moderated_for_workflows(
            &app.db,
            &pairs,
            &["live".to_string()],
            None,
            Some(&wf),
            500,
        )
        .await
        .expect("list");
        assert!(
            rows.iter().all(|r| r.id != item.id),
            "a legacy published revision is published in its own workflow: {rows:?}"
        );
    });
}

#[test]
fn one_import_may_turn_moderation_off_and_drop_the_workflow() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let (ty, wf) = setup(app, "dropall").await;
        let dir = TempConfigDir::new("dropall");
        with_workflows_lock(&app.db, async {
            let mut workflows = current_workflows(&app.db).await;
            workflows.retain(|w| w.get("id").and_then(|v| v.as_str()) != Some(wf.as_str()));
            dir.write(
                "variable.dropall.yml",
                &serde_yml::to_string(&json!({
                    "key": moderation::WORKFLOWS_KEY,
                    "value": { "workflows": workflows },
                }))
                .unwrap(),
            );
            dir.write(
                &format!("item_type.{ty}.yml"),
                &item_type_yaml(&ty, &wf).replace("moderation: true", "moderation: false"),
            );
            trovato_kernel::config_storage::yaml::import_config(
                app.config_storage().as_ref(),
                &app.db,
                dir.path(),
                false,
            )
            .await
            .expect("the type no longer depends on the workflow it drops");
        })
        .await;
    });
}

// ---------------------------------------------------------------------------
// Only valid workflows, and no way round one (B403)
// ---------------------------------------------------------------------------

/// The review workflow with a state nothing leads to.
fn unreachable_workflow_json(id: &str) -> serde_json::Value {
    let mut workflow = review_workflow_json(id);
    workflow["states"].as_array_mut().unwrap().push(json!(
        {"id": "legal_hold", "label": "Legal hold", "published": false, "default_revision": true}
    ));
    workflow
}

#[test]
fn config_import_refuses_a_state_nothing_leads_to() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let id = format!("unreachable_{}", unique());
        let dir = TempConfigDir::new("unreachable");
        dir.write(
            "variable.unreachable.yml",
            &serde_yml::to_string(&json!({
                "key": moderation::WORKFLOWS_KEY,
                "value": { "workflows": [unreachable_workflow_json(&id)] },
            }))
            .unwrap(),
        );
        let message = import_fails(app, &dir).await;
        assert!(
            message.contains("'legal_hold'") && message.contains(&id),
            "{message}"
        );
    });
}

/// A type is not given a workflow that is not valid, however it came to be
/// stored: the form says what is wrong with it, every problem.
#[test]
fn the_content_type_form_refuses_an_invalid_workflow_listing_its_problems() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let (ty, wf) = setup(app, "badform").await;
        let bad = format!("bad_{}", unique());
        let mut workflow = unreachable_workflow_json(&bad);
        workflow["states"][3]["default_revision"] = json!(false);
        workflow["states"]
            .as_array_mut()
            .unwrap()
            .retain(|s| s["id"] != "archived");
        // `published` meaning something else in two stored workflows would be a
        // problem of the value, not of this one: give it a state of its own.
        workflow["states"][3]["id"] = json!("aired");
        workflow["transitions"][3]["to"] = json!("aired");
        workflow["transitions"][1]["from"] = json!(["draft"]);
        workflow["transitions"][4]["from"] = json!(["aired"]);
        merge_workflow(app, workflow).await;

        let ip = test_ip_for("b403badform");
        let (_, cookies) = common::user_holding(app, "b403badform", &["administer site"]).await;
        let uri = format!("/admin/structure/types/{ty}/edit");
        let (status, html) = get(app, &cookies, &uri, &ip).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        let hidden = |name: &str| {
            let at = html.find(&format!(r#"name="{name}""#)).expect(name);
            let start = html[..at].rfind('<').unwrap();
            let tag = &html[start..at + html[at..].find('>').unwrap()];
            let value = tag.find(r#"value=""#).unwrap() + 7;
            tag[value..value + tag[value..].find('"').unwrap()].to_string()
        };
        let body = [
            ("_token", hidden("_token")),
            ("_form_build_id", hidden("_form_build_id")),
            ("label", ty.clone()),
            ("title_label", "Title".to_string()),
            ("moderation", "1".to_string()),
            ("moderation_workflow", bad.clone()),
        ]
        .iter()
        .map(|(k, v)| format!("{k}={}", urlencoding::encode(v)))
        .collect::<Vec<_>>()
        .join("&");
        let response = app
            .request_with_cookies(
                Request::builder()
                    .method("POST")
                    .uri(&uri)
                    .header("content-type", "application/x-www-form-urlencoded")
                    .header("x-forwarded-for", &ip)
                    .body(Body::from(body))
                    .unwrap(),
                &cookies,
            )
            .await;
        let status = response.status();
        let page = body_string(response).await;
        assert_ne!(status, StatusCode::SEE_OTHER, "the save was accepted");
        for problem in ["aired", "legal_hold", "archived"] {
            assert!(
                page.contains(&format!("&#x27;{problem}&#x27;"))
                    || page.contains(&format!("&#39;{problem}&#39;"))
                    || page.contains(&format!("'{problem}'")),
                "the page names the problem with {problem}: {page}"
            );
        }
        let stored: serde_json::Value =
            sqlx::query_scalar("SELECT settings FROM item_type WHERE type = $1")
                .bind(&ty)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(
            stored["moderation_workflow"],
            json!(wf),
            "nothing was saved"
        );
    });
}

/// A type whose stored workflow is not valid is moderated by the built-in
/// editorial workflow, whose permissions are its own.
#[test]
fn an_invalid_stored_workflow_moderates_nothing() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let bad = format!("stored_{}", unique());
        let ty = format!("b403_stored_{}", unique());
        merge_workflow(app, unreachable_workflow_json(&bad)).await;
        make_type(app, &ty, &bad).await;
        let used = app.state.items().moderation_workflow(&ty).await;
        assert_eq!(used, Some(moderation::builtin_editorial()));
    });
}

/// An import makes no transition the workflow does not have: a record that
/// says a draft in review is published does not skip its approval.
#[test]
fn an_import_cannot_publish_past_the_review() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let (ty, _) = setup(app, "import").await;
        let author = real(app, "b403review", &[]).await;
        let mut input = new_item(&ty, "In review", &author);
        input.author_id = author.id;
        let item = app
            .state
            .items()
            .create_moderated(input, None, None, &admin())
            .await
            .expect("create");
        forget(app, item.id);
        moderate(app, item.id, &admin(), None, Some("in_review"))
            .await
            .expect("submit");

        let record = json!({
            "type": "item", "id": item.id, "item_type": ty, "title": "Past the review",
            "author_id": author.id, "status": 1, "created": item.created,
            "changed": item.changed + 60, "fields": {}
        })
        .to_string();
        let error = trovato_kernel::import::import(&app.state, record.as_bytes(), false)
            .await
            .expect_err("the import must be refused");
        assert!(format!("{error:#}").contains("in_review"), "{error:#}");
        assert_eq!(row(app, item.id).await, ("In review".to_string(), 0));

        // The same item in a set of config files.
        let dir = TempConfigDir::new("item_past_review");
        dir.write(
            &format!("item.{}.yml", item.id),
            &format!(
                "id: {}\ntype: {ty}\ntitle: Past the review\nstatus: 1\n",
                item.id
            ),
        );
        let message = import_fails(app, &dir).await;
        assert!(message.contains("in_review"), "{message}");
        assert_eq!(row(app, item.id).await, ("In review".to_string(), 0));
        assert_eq!(latest(app, item.id).await.1.as_deref(), Some("in_review"));
    });
}

/// A config import that a workflow allows records the state it reached, on a
/// revision of its own.
#[test]
fn a_config_import_of_an_item_records_its_state() {
    run_test(async {
        let app = shared_app().await;
        site_wide().await;
        let (ty, _) = setup(app, "cfgitem").await;
        let id = Uuid::now_v7();
        forget(app, id);
        for (title, status, state) in [("Set live", 1, "published"), ("Set aside", 0, "archived")] {
            let dir = TempConfigDir::new("item_state");
            dir.write(
                &format!("item.{id}.yml"),
                &format!("id: {id}\ntype: {ty}\ntitle: {title}\nstatus: {status}\n"),
            );
            trovato_kernel::config_storage::yaml::import_config(
                app.config_storage().as_ref(),
                &app.db,
                dir.path(),
                false,
            )
            .await
            .expect("import");
            assert_eq!(row(app, id).await, (title.to_string(), status));
            assert_eq!(
                latest(app, id).await,
                (title.to_string(), Some(state.to_string()))
            );
        }
    });
}
