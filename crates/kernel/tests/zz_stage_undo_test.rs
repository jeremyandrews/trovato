#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Undo a whole stage publish (B432), through the JSON API a client uses:
//! `GET /api/v1/stage-publishes/{id}/undo-review` and
//! `POST /api/v1/stage-publishes/{id}/undo` (with `review: true`, it
//! prepares the undo and answers its review).
//!
//! One seeded stage overwrites a Live item (a pending revision), creates an
//! item, deletes a Live item that has a Live alias and a Live menu link, and
//! moves a Live alias to a new path (the old row deleted, a new one staged).
//! After the publish and its undo, Live is what it was before the publish,
//! compared as a snapshot of every touched row, ids included; the undo of the
//! undo gives the state after the publish back.
//!
//! A Live edit made after the publish is a `live_modified` conflict of the
//! undo: Skip keeps it, Overwrite restores what was there before. That holds
//! for an item, for an alias or menu link edited in place, and for an alias
//! or menu link added since to an item the undo removes. A stale undo review
//! is refused and changes nothing, a user without `publish stages` is
//! refused, and a publish whose stage was deleted is undone all the same.
//!
//! Looking at an undo changes nothing; the stage an undo is prepared on is
//! published only by that undo and only as built. A deleted item comes back
//! with the references other items make to it, a restored menu link under
//! its restored parent whichever came first, and an item the publish changed
//! that Live deleted since is said, before the button, not to come back.
//!
//! Named to sort after every other kernel test target.
//!
//! Requires Postgres and Redis; runs in CI.

mod common;

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, run_test, shared_app};
use sqlx::PgPool;
use uuid::Uuid;

use trovato_kernel::models::stage::{CreateStage, LIVE_STAGE_ID, Stage};

// =============================================================================
// Requests
// =============================================================================

async fn json_of(response: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null)
}

/// The CSRF token of `cookies`'s session, from a page's meta tag.
async fn csrf(app: &TestApp, cookies: &str) -> String {
    let response = app
        .request_with_cookies(
            Request::get("/user/profile").body(Body::empty()).unwrap(),
            cookies,
        )
        .await;
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let html = String::from_utf8_lossy(&bytes).to_string();
    let pos = html.find("csrf-token").expect("csrf-token meta tag");
    let start = html[pos..].find("content=\"").map(|p| pos + p + 9).unwrap();
    let end = html[start..].find('"').map(|p| start + p).unwrap();
    html[start..end].to_string()
}

async fn api_get(app: &TestApp, cookies: &str, path: &str) -> (StatusCode, serde_json::Value) {
    let response = app
        .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    (status, json_of(response).await)
}

async fn api_post(
    app: &TestApp,
    cookies: &str,
    path: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let token = csrf(app, cookies).await;
    let response = app
        .request_with_cookies(
            Request::post(path)
                .header("content-type", "application/json")
                .header("x-csrf-token", token)
                .body(Body::from(body.to_string()))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, json_of(response).await)
}

/// Review and publish `stage` as an editor would, skipping every conflict.
/// Returns the publish record's id.
async fn publish(app: &TestApp, cookies: &str, stage: Uuid) -> Uuid {
    let (status, review) = api_get(app, cookies, &format!("/api/v1/stages/{stage}/review")).await;
    assert_eq!(status, StatusCode::OK, "review: {review}");
    let (status, outcome) = api_post(
        app,
        cookies,
        &format!("/api/v1/stages/{stage}/publish"),
        serde_json::json!({ "fingerprint": review["fingerprint"], "overwrite": [] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "publish: {outcome}");
    outcome["publish_id"]
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
        .unwrap_or_else(|| panic!("a publish record: {outcome}"))
}

/// The undo review of `publish_id` with `overwrite`, the undo prepared
/// first when it is not (`POST .../undo` with `review: true`).
async fn undo_review(
    app: &TestApp,
    cookies: &str,
    publish_id: Uuid,
    overwrite: &[String],
) -> serde_json::Value {
    let (status, review) = api_post(
        app,
        cookies,
        &format!("/api/v1/stage-publishes/{publish_id}/undo"),
        serde_json::json!({ "review": true, "overwrite": overwrite }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "undo review: {review}");
    assert_eq!(review["prepared"], true, "{review}");
    review
}

/// The undo review `GET` answers, which prepares nothing.
async fn undo_review_get(app: &TestApp, cookies: &str, publish_id: Uuid) -> serde_json::Value {
    let (status, review) = api_get(
        app,
        cookies,
        &format!("/api/v1/stage-publishes/{publish_id}/undo-review"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "undo review: {review}");
    review
}

/// The generated stage of `publish_id`'s undo, if it was prepared.
async fn undo_stage_of(pool: &PgPool, publish_id: Uuid) -> Option<Uuid> {
    sqlx::query_scalar("SELECT undo_stage_id FROM stage_publish WHERE id = $1")
        .bind(publish_id)
        .fetch_one(pool)
        .await
        .expect("read the publish record")
}

/// Undo `publish_id` as `review` showed it, with `overwrite`.
async fn undo(
    app: &TestApp,
    cookies: &str,
    publish_id: Uuid,
    review: &serde_json::Value,
    overwrite: &[String],
) -> (StatusCode, serde_json::Value) {
    api_post(
        app,
        cookies,
        &format!("/api/v1/stage-publishes/{publish_id}/undo"),
        serde_json::json!({ "fingerprint": review["fingerprint"], "overwrite": overwrite }),
    )
    .await
}

/// Undo `publish_id` with every conflict skipped, as reviewed; the undo's
/// own publish record.
async fn undo_clean(app: &TestApp, cookies: &str, publish_id: Uuid) -> Uuid {
    let review = undo_review(app, cookies, publish_id, &[]).await;
    assert_eq!(
        review["conflicts"].as_array().map(Vec::len),
        Some(0),
        "a clean undo has no conflict: {review}"
    );
    let (status, outcome) = undo(app, cookies, publish_id, &review, &[]).await;
    assert_eq!(status, StatusCode::OK, "undo: {outcome}");
    outcome["publish_id"]
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
        .unwrap_or_else(|| panic!("the undo's publish record: {outcome}"))
}

// =============================================================================
// Fixtures, each removed when the test ends
// =============================================================================

/// Stages the test made, the generated undo stages among them, and the
/// publish records: removed last, after every item and row on them.
#[derive(Clone, Default)]
struct Owned {
    stages: Arc<Mutex<Vec<Uuid>>>,
    publishes: Arc<Mutex<Vec<Uuid>>>,
    /// Signed in users, removed after what they did (a stage deletion names
    /// its user).
    users: Arc<Mutex<Vec<Uuid>>>,
}

impl Owned {
    /// Register the removal; call before anything else is made, so it runs
    /// after every other cleanup of the test.
    fn new(pool: &PgPool) -> Self {
        let owned = Self::default();
        let this = owned.clone();
        let pool = pool.clone();
        common::defer_cleanup(move || async move {
            let publishes: Vec<Uuid> = this.publishes.lock().unwrap().clone();
            let mut stages: Vec<Uuid> = this.stages.lock().unwrap().clone();
            // The generated stages of the undos.
            let generated: Vec<Uuid> = sqlx::query_scalar(
                "SELECT undo_stage_id FROM stage_publish WHERE (id = ANY($1) OR stage_id = ANY($2)) \
                 AND undo_stage_id IS NOT NULL",
            )
            .bind(&publishes)
            .bind(&stages)
            .fetch_all(&pool)
            .await
            .unwrap_or_default();
            stages.extend(generated);
            for sql in [
                "DELETE FROM stage_item_revision WHERE stage_id = ANY($1)",
                "DELETE FROM stage_deletion WHERE stage_id = ANY($1)",
                "DELETE FROM url_alias WHERE stage_id = ANY($1)",
                "DELETE FROM item WHERE kind = 7 AND stage_id = ANY($1)",
                "DELETE FROM item WHERE stage_id = ANY($1)",
                "DELETE FROM stage_publish WHERE stage_id = ANY($1)",
                "DELETE FROM category_tag WHERE id = ANY($1) AND category_id = 'stages'",
            ] {
                sqlx::query(sql).bind(&stages).execute(&pool).await.ok();
            }
            sqlx::query("DELETE FROM stage_publish WHERE id = ANY($1)")
                .bind(&publishes)
                .execute(&pool)
                .await
                .ok();
            let users: Vec<Uuid> = this.users.lock().unwrap().clone();
            sqlx::query("DELETE FROM users WHERE id = ANY($1)")
                .bind(&users)
                .execute(&pool)
                .await
                .ok();
        });
        owned
    }

    fn publish(&self, id: Uuid) -> Uuid {
        self.publishes.lock().unwrap().push(id);
        id
    }
}

async fn create_stage(pool: &PgPool, owned: &Owned, prefix: &str) -> Stage {
    let id = Uuid::now_v7().simple().to_string();
    let suffix = &id[24..];
    let stage = Stage::create(
        pool,
        CreateStage {
            label: format!("{prefix} {suffix}"),
            machine_name: format!("{prefix}_{suffix}"),
            description: None,
            visibility: None,
            is_default: None,
            weight: None,
        },
    )
    .await
    .expect("create stage");
    owned.stages.lock().unwrap().push(stage.id);
    stage
}

async fn create_user(pool: &PgPool, prefix: &str) -> Uuid {
    let id = Uuid::now_v7();
    let name = format!("{prefix}_{}", id.simple());
    sqlx::query("INSERT INTO users (id, name, pass, mail, status) VALUES ($1, $2, 'test', $3, 1)")
        .bind(id)
        .bind(&name)
        .bind(format!("{name}@example.com"))
        .execute(pool)
        .await
        .expect("create user");
    let pool = pool.clone();
    common::defer_cleanup(move || async move {
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .ok();
    });
    id
}

fn fields(body: &str) -> serde_json::Value {
    serde_json::json!({ "field_b432_note": body })
}

/// An item row and its first revision, on `stage`, removed by id when the
/// test ends (wherever an undo left it).
async fn insert_item(pool: &PgPool, stage: Uuid, author: Uuid, title: &str, at: i64) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, changed, \
         promote, sticky, fields, stage_id, item_group_id) \
         VALUES ($1, NULL, 'page', $2, $3, 1, $4, $4, 0, 0, '{}', $5, $6)",
    )
    .bind(id)
    .bind(title)
    .bind(author)
    .bind(at)
    .bind(stage)
    .bind(id)
    .execute(pool)
    .await
    .expect("create item");
    let cleanup_pool = pool.clone();
    common::defer_cleanup(move || async move {
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&cleanup_pool)
            .await
            .ok();
    });
    add_revision(pool, id, author, title, &format!("{title} body"), at).await;
    id
}

/// A new current revision of `item`, as a Live edit makes.
async fn add_revision(
    pool: &PgPool,
    item: Uuid,
    author: Uuid,
    title: &str,
    body: &str,
    at: i64,
) -> Uuid {
    let revision = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created) \
         VALUES ($1, $2, $3, $4, 1, $5, $6)",
    )
    .bind(revision)
    .bind(item)
    .bind(author)
    .bind(title)
    .bind(fields(body))
    .bind(at)
    .execute(pool)
    .await
    .expect("create revision");
    sqlx::query(
        "UPDATE item SET current_revision_id = $1, changed = $2, title = $3, fields = $4 WHERE id = $5",
    )
    .bind(revision)
    .bind(at)
    .bind(title)
    .bind(fields(body))
    .bind(item)
    .execute(pool)
    .await
    .expect("set current revision");
    revision
}

/// A pending revision of Live `item` in `stage`, based on its current one.
async fn add_pending(
    pool: &PgPool,
    stage: Uuid,
    item: Uuid,
    author: Uuid,
    title: &str,
    at: i64,
) -> Uuid {
    let revision = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, stage_id) \
         VALUES ($1, $2, $3, $4, 1, $5, $6, $7)",
    )
    .bind(revision)
    .bind(item)
    .bind(author)
    .bind(title)
    .bind(fields(&format!("{title} body")))
    .bind(at)
    .bind(stage)
    .execute(pool)
    .await
    .expect("create pending revision");
    sqlx::query(
        "INSERT INTO stage_item_revision (stage_id, item_id, revision_id, base_revision_id, staged_by, staged_at) \
         SELECT $1, id, $2, current_revision_id, $3, $4 FROM item WHERE id = $5",
    )
    .bind(stage)
    .bind(revision)
    .bind(author)
    .bind(at)
    .bind(item)
    .execute(pool)
    .await
    .expect("point the stage at its revision");
    revision
}

async fn insert_alias(pool: &PgPool, stage: Uuid, source: &str, alias: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO url_alias (id, source, alias, language, stage_id, created) VALUES ($1, $2, $3, 'en', $4, $5)",
    )
    .bind(id)
    .bind(source)
    .bind(alias)
    .bind(stage)
    .bind(chrono::Utc::now().timestamp())
    .execute(pool)
    .await
    .expect("create alias");
    let cleanup_pool = pool.clone();
    common::defer_cleanup(move || async move {
        sqlx::query("DELETE FROM url_alias WHERE id = $1")
            .bind(id)
            .execute(&cleanup_pool)
            .await
            .ok();
    });
    id
}

async fn insert_link(pool: &PgPool, stage: Uuid, path: &str, title: &str) -> Uuid {
    let id = Uuid::now_v7();
    let now = chrono::Utc::now().timestamp();
    common::menu_links::put(
        pool,
        &[common::menu_links::Link {
            id,
            stage_id: stage,
            created: now,
            changed: now,
            ..common::menu_links::Link::new(
                trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
                "main",
                path,
                title,
            )
        }],
    )
    .await;
    let cleanup_pool = pool.clone();
    common::defer_cleanup(move || async move {
        sqlx::query("DELETE FROM item WHERE kind = 7 AND id = $1")
            .bind(id)
            .execute(&cleanup_pool)
            .await
            .ok();
    });
    id
}

async fn record_deletion(pool: &PgPool, stage: Uuid, entity_type: &str, id: Uuid, at: i64) {
    sqlx::query(
        "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) \
         VALUES ($1, $2, $3, $4)",
    )
    .bind(stage)
    .bind(entity_type)
    .bind(id.to_string())
    .bind(at)
    .execute(pool)
    .await
    .expect("record deletion");
}

/// One stage holding each kind of change the file header names.
struct Seed {
    stage: Uuid,
    /// The Live item the stage overwrites.
    changed: Uuid,
    /// The item the stage creates.
    created: Uuid,
    /// The Live item the stage deletes, with its alias and menu link.
    deleted: Uuid,
    /// Its alias path.
    deleted_alias: String,
    /// The alias of `changed` moved from `old_path` to `new_path`.
    old_path: String,
    new_path: String,
}

impl Seed {
    fn items(&self) -> Vec<Uuid> {
        vec![self.changed, self.created, self.deleted]
    }

    fn paths(&self) -> Vec<String> {
        vec![
            self.deleted_alias.clone(),
            self.old_path.clone(),
            self.new_path.clone(),
        ]
    }
}

async fn seed(pool: &PgPool, owned: &Owned, prefix: &str) -> Seed {
    let stage = create_stage(pool, owned, prefix).await;
    let author = create_user(pool, prefix).await;
    let at = chrono::Utc::now().timestamp() - 600;
    let tag = Uuid::now_v7().simple().to_string();

    let changed = insert_item(pool, LIVE_STAGE_ID, author, "B432 changed, before", at).await;
    add_pending(
        pool,
        stage.id,
        changed,
        author,
        "B432 changed, after",
        at + 10,
    )
    .await;

    let created = insert_item(pool, stage.id, author, "B432 created", at + 20).await;

    let deleted = insert_item(pool, LIVE_STAGE_ID, author, "B432 deleted", at).await;
    // A second revision, so the deleted item comes back with its history.
    add_revision(pool, deleted, author, "B432 deleted", "second", at + 5).await;
    let deleted_alias = format!("/b432-deleted-{tag}");
    insert_alias(
        pool,
        LIVE_STAGE_ID,
        &format!("/item/{deleted}"),
        &deleted_alias,
    )
    .await;
    insert_link(
        pool,
        LIVE_STAGE_ID,
        &format!("/item/{deleted}"),
        "B432 deleted link",
    )
    .await;
    record_deletion(pool, stage.id, "item", deleted, at + 30).await;

    let old_path = format!("/b432-old-{tag}");
    let new_path = format!("/b432-new-{tag}");
    let old_alias = insert_alias(pool, LIVE_STAGE_ID, &format!("/item/{changed}"), &old_path).await;
    record_deletion(pool, stage.id, "url_alias", old_alias, at + 40).await;
    insert_alias(pool, stage.id, &format!("/item/{changed}"), &new_path).await;

    Seed {
        stage: stage.id,
        changed,
        created,
        deleted,
        deleted_alias,
        old_path,
        new_path,
    }
}

/// Everything Live holds of the seed's items, aliases and menu links, as
/// JSON text, ids included: each item row with its current revision's
/// values (an undo stages a new revision carrying the old values, so the
/// revision id and the change time are left out), every Live alias and menu
/// link pointing at the items or the aliases, whole rows.
async fn live_snapshot(pool: &PgPool, seed: &Seed) -> String {
    let sources: Vec<String> = seed.items().iter().map(|i| format!("/item/{i}")).collect();
    let mut paths = sources.clone();
    paths.extend(seed.paths());
    let items: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT (to_jsonb(i) - 'changed' - 'current_revision_id' - 'search_vector') \
         || jsonb_build_object('current', jsonb_build_object('title', r.title, 'status', r.status, \
         'fields', r.fields)) FROM item i LEFT JOIN item_revision r ON r.id = i.current_revision_id \
         WHERE i.id = ANY($1) AND i.stage_id = $2 ORDER BY i.id",
    )
    .bind(seed.items())
    .bind(LIVE_STAGE_ID)
    .fetch_all(pool)
    .await
    .expect("snapshot items");
    let aliases: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT to_jsonb(a) FROM url_alias a WHERE a.stage_id = $1 \
         AND (a.source = ANY($2) OR a.alias = ANY($3)) ORDER BY a.id",
    )
    .bind(LIVE_STAGE_ID)
    .bind(&sources)
    .bind(seed.paths())
    .fetch_all(pool)
    .await
    .expect("snapshot aliases");
    let links: Vec<serde_json::Value> = sqlx::query_scalar(common::menu_links::sql("SELECT to_jsonb(l) FROM {links} l WHERE l.stage_id = $1 AND l.path = ANY($2) ORDER BY l.id"),
    )
    .bind(LIVE_STAGE_ID)
    .bind(&paths)
    .fetch_all(pool)
    .await
    .expect("snapshot menu links");
    serde_json::to_string_pretty(&serde_json::json!({
        "items": items,
        "aliases": aliases,
        "menu_links": links,
    }))
    .unwrap()
}

/// The revision ids of `item`, oldest first.
async fn revisions_of(pool: &PgPool, item: Uuid) -> Vec<Uuid> {
    sqlx::query_scalar("SELECT id FROM item_revision WHERE item_id = $1 ORDER BY id")
        .bind(item)
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn current_title(pool: &PgPool, item: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT title FROM item WHERE id = $1 AND stage_id = $2")
        .bind(item)
        .bind(LIVE_STAGE_ID)
        .fetch_optional(pool)
        .await
        .unwrap()
}

/// A signed in user holding `permissions`, removed when the test ends; their
/// session cookies.
async fn holding(app: &TestApp, owned: &Owned, prefix: &str, permissions: &[&str]) -> String {
    let (id, cookies) = common::user_holding(app, prefix, permissions).await;
    owned.users.lock().unwrap().push(id);
    cookies
}

async fn publisher(app: &TestApp, owned: &Owned) -> String {
    holding(app, owned, "b432pub", &["publish stages", "use stages"]).await
}

// =============================================================================
// Tests
// =============================================================================

/// The undo returns every touched row to its state before the publish, the
/// deleted item with its original id and revisions, its alias and menu link;
/// the undo of the undo returns them to the state after the publish.
#[test]
fn undo_returns_live_to_before_the_publish_and_undoing_the_undo_to_after() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let seed = seed(&app.db, &owned, "b432un").await;
        let cookies = publisher(app, &owned).await;
        let deleted_revisions = revisions_of(&app.db, seed.deleted).await;

        let before = live_snapshot(&app.db, &seed).await;
        let published = owned.publish(publish(app, &cookies, seed.stage).await);
        let after = live_snapshot(&app.db, &seed).await;
        assert_ne!(before, after, "the publish changed Live");
        assert_eq!(current_title(&app.db, seed.deleted).await, None);

        let undone = owned.publish(undo_clean(app, &cookies, published).await);
        assert_eq!(
            live_snapshot(&app.db, &seed).await,
            before,
            "the undo returns Live to its state before the publish"
        );
        assert_eq!(
            revisions_of(&app.db, seed.deleted).await,
            deleted_revisions,
            "the deleted item comes back with its revisions"
        );

        // The records say which undid which.
        let (status, original) = api_get(
            app,
            &cookies,
            &format!("/api/v1/stage-publishes/{published}/undo-review"),
        )
        .await;
        assert_ne!(
            status,
            StatusCode::OK,
            "an undone publish is not undone twice: {original}"
        );

        owned.publish(undo_clean(app, &cookies, undone).await);
        assert_eq!(
            live_snapshot(&app.db, &seed).await,
            after,
            "the undo of the undo returns Live to its state after the publish"
        );
    });
}

/// A Live edit made after the publish is a `live_modified` conflict of the
/// undo, skipped unless Overwrite is chosen: Skip keeps the edit, Overwrite
/// restores the item as it was before the publish.
#[test]
fn a_later_live_edit_is_a_conflict_skip_keeps_it_and_overwrite_restores() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let cookies = publisher(app, &owned).await;
        let author = create_user(&app.db, "b432ed").await;
        let at = chrono::Utc::now().timestamp() - 600;

        for overwrite in [false, true] {
            let stage = create_stage(&app.db, &owned, "b432ed").await;
            let item = insert_item(&app.db, LIVE_STAGE_ID, author, "B432 edit, before", at).await;
            add_pending(
                &app.db,
                stage.id,
                item,
                author,
                "B432 edit, published",
                at + 1,
            )
            .await;
            let published = owned.publish(publish(app, &cookies, stage.id).await);
            assert_eq!(
                current_title(&app.db, item).await.as_deref(),
                Some("B432 edit, published")
            );
            add_revision(&app.db, item, author, "B432 edit, later", "later", at + 2).await;

            let key = format!("item:{item}");
            let review = undo_review(app, &cookies, published, &[]).await;
            let conflict = review["conflicts"]
                .as_array()
                .and_then(|c| c.iter().find(|c| c["entity_key"] == key.as_str()))
                .unwrap_or_else(|| panic!("the later edit is a conflict: {review}"));
            assert_eq!(conflict["code"], "live_modified", "{conflict}");
            assert_eq!(
                conflict["choice"], "skip",
                "Skip is the default: {conflict}"
            );

            let chosen: Vec<String> = if overwrite { vec![key.clone()] } else { vec![] };
            let review = undo_review(app, &cookies, published, &chosen).await;
            let (status, outcome) = undo(app, &cookies, published, &review, &chosen).await;
            assert_eq!(status, StatusCode::OK, "undo: {outcome}");
            if let Some(id) = outcome["publish_id"].as_str() {
                owned.publish(Uuid::parse_str(id).unwrap());
            }
            let expected = if overwrite {
                "B432 edit, before"
            } else {
                "B432 edit, later"
            };
            assert_eq!(
                current_title(&app.db, item).await.as_deref(),
                Some(expected),
                "overwrite {overwrite}"
            );
        }
    });
}

/// An undo whose review is stale (Live changed since) is refused with the
/// fresh review and changes nothing.
#[test]
fn a_stale_undo_review_is_refused_and_changes_nothing() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let cookies = publisher(app, &owned).await;
        let author = create_user(&app.db, "b432st").await;
        let at = chrono::Utc::now().timestamp() - 600;
        let stage = create_stage(&app.db, &owned, "b432st").await;
        let item = insert_item(&app.db, LIVE_STAGE_ID, author, "B432 stale, before", at).await;
        add_pending(
            &app.db,
            stage.id,
            item,
            author,
            "B432 stale, published",
            at + 1,
        )
        .await;
        let published = owned.publish(publish(app, &cookies, stage.id).await);

        let review = undo_review(app, &cookies, published, &[]).await;
        add_revision(&app.db, item, author, "B432 stale, later", "later", at + 2).await;
        let (status, body) = undo(app, &cookies, published, &review, &[]).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(
            current_title(&app.db, item).await.as_deref(),
            Some("B432 stale, later"),
            "a refused undo writes nothing"
        );
        let undone_by: Option<Uuid> =
            sqlx::query_scalar("SELECT undone_by FROM stage_publish WHERE id = $1")
                .bind(published)
                .fetch_one(&app.db)
                .await
                .expect("read the publish record");
        assert_eq!(undone_by, None, "a refused undo is not recorded");
    });
}

/// Without `publish stages`, the undo review and the undo are refused.
#[test]
fn undo_needs_publish_stages() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let cookies = publisher(app, &owned).await;
        let author = create_user(&app.db, "b432pe").await;
        let at = chrono::Utc::now().timestamp() - 600;
        let stage = create_stage(&app.db, &owned, "b432pe").await;
        let item = insert_item(&app.db, LIVE_STAGE_ID, author, "B432 perm, before", at).await;
        add_pending(
            &app.db,
            stage.id,
            item,
            author,
            "B432 perm, published",
            at + 1,
        )
        .await;
        let published = owned.publish(publish(app, &cookies, stage.id).await);

        let reader = holding(app, &owned, "b432rd", &["use stages"]).await;
        let (status, _) = api_get(
            app,
            &reader,
            &format!("/api/v1/stage-publishes/{published}/undo-review"),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = api_post(
            app,
            &reader,
            &format!("/api/v1/stage-publishes/{published}/undo"),
            serde_json::json!({ "fingerprint": "0".repeat(64), "overwrite": [] }),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(
            current_title(&app.db, item).await.as_deref(),
            Some("B432 perm, published"),
            "a refused undo writes nothing"
        );
    });
}

/// A publish whose stage was deleted since is undone all the same: the
/// record is all an undo needs.
#[test]
fn a_publish_whose_stage_was_deleted_is_undone() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let seed = seed(&app.db, &owned, "b432dl").await;
        let cookies = publisher(app, &owned).await;

        let before = live_snapshot(&app.db, &seed).await;
        let published = owned.publish(publish(app, &cookies, seed.stage).await);
        assert!(
            Stage::delete(&app.db, seed.stage).await.expect("delete"),
            "the published stage is deleted"
        );
        owned.publish(undo_clean(app, &cookies, published).await);
        assert_eq!(live_snapshot(&app.db, &seed).await, before);
    });
}

// =============================================================================
// The screens
// =============================================================================

fn html_unescape(value: &str) -> String {
    value
        .replace("&#x2F;", "/")
        .replace("&#x27;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

async fn page(app: &TestApp, cookies: &str, path: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (status, html_unescape(&String::from_utf8_lossy(&bytes)))
}

/// Every hidden input and checked radio of the form `form_id` on `html`.
fn posted_fields(html: &str, form_id: &str) -> Vec<(String, String)> {
    let form = common::form_in(html, form_id)
        .unwrap_or_else(|| panic!("the page must carry the form {form_id}: {html}"));
    let attr = |tag: &str, name: &str| -> Option<String> {
        let needle = format!(" {name}=\"");
        let at = tag.find(&needle)? + needle.len();
        let end = tag[at..].find('"')? + at;
        Some(tag[at..end].to_string())
    };
    let mut out = Vec::new();
    let mut rest = form;
    while let Some(at) = rest.find("<input") {
        let tail = &rest[at..];
        let end = tail.find('>').map_or(tail.len(), |e| e + 1);
        let tag = &tail[..end];
        rest = &tail[end..];
        let kind = attr(tag, "type").unwrap_or_else(|| "text".into());
        let Some(name) = attr(tag, "name") else {
            continue;
        };
        let value = attr(tag, "value").unwrap_or_else(|| "on".into());
        if kind == "hidden" || ((kind == "radio" || kind == "checkbox") && tag.contains(" checked"))
        {
            out.push((name, html_unescape(&value)));
        }
    }
    out
}

async fn post_form(
    app: &TestApp,
    cookies: &str,
    path: &str,
    fields: &[(String, String)],
) -> axum::response::Response {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields.iter().map(|(k, v)| (k.as_str(), v.as_str())))
        .finish();
    app.request_with_cookies(
        Request::post(path)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(body))
            .unwrap(),
        cookies,
    )
    .await
}

/// The result page offers the undo; its confirm page says in sentences what
/// goes back and has one button, and showing it prepares nothing; the button
/// prepares the undo and, nothing needing a decision, carries it out in the
/// same step. The undo lands on its own result page,
/// which offers undo again; the original says it was undone, and its undo
/// page links the undo instead of offering a second one.
#[test]
fn the_screens_undo_a_publish_in_one_step_when_clean() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let seed = seed(&app.db, &owned, "b432sc").await;
        let cookies = publisher(app, &owned).await;
        let before = live_snapshot(&app.db, &seed).await;
        let published = owned.publish(publish(app, &cookies, seed.stage).await);
        let base = "/admin/content/stages";
        let result = format!("{base}/{}/publishes/{published}", seed.stage);
        let undo_path = format!("{result}/undo");

        let (status, html) = page(app, &cookies, &result).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(html.contains(&format!("href=\"{undo_path}\"")), "{html}");
        assert!(html.contains("Undo this publish"), "{html}");
        let (_, review_html) = page(app, &cookies, &format!("{base}/{}", seed.stage)).await;
        assert!(
            review_html.contains(&format!("href=\"{undo_path}\"")),
            "the publish history offers the undo: {review_html}"
        );

        let (status, html) = page(app, &cookies, &undo_path).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(
            html.contains(
                "1 item returns to its earlier version, 1 new item is removed, 1 deleted item and its alias and its menu link come back"
            ),
            "the confirm page says what goes back: {html}"
        );
        assert!(html.contains("Undo publish checks Live first."), "{html}");
        assert_eq!(
            undo_stage_of(&app.db, published).await,
            None,
            "showing the confirm page prepares nothing"
        );
        let form = common::form_in(&html, "stage_undo_form").expect("the undo form");
        assert_eq!(
            form.matches("type=\"submit\"").count(),
            1,
            "one button: {form}"
        );
        assert!(form.contains("Undo publish"), "{form}");
        assert!(
            !form.contains("type=\"radio\""),
            "no decision when clean: {form}"
        );

        let fields = posted_fields(&html, "stage_undo_form");
        let response = post_form(app, &cookies, &undo_path, &fields).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let landed = response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        let undone: Uuid = landed
            .rsplit('/')
            .next()
            .and_then(|s| Uuid::parse_str(s).ok())
            .unwrap_or_else(|| panic!("lands on the undo's result page: {landed}"));
        owned.publish(undone);
        assert_eq!(live_snapshot(&app.db, &seed).await, before);

        let (status, html) = page(app, &cookies, &landed).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(
            html.contains(&format!("href=\"{landed}/undo\"")),
            "the undo offers undo: {html}"
        );
        assert!(
            html.contains("This publish undid an earlier one."),
            "{html}"
        );

        let (_, html) = page(app, &cookies, &result).await;
        assert!(html.contains("This publish was undone."), "{html}");
        assert!(
            html.contains(&format!("href=\"{landed}\"")),
            "links the undo: {html}"
        );
        assert!(!html.contains(&format!("href=\"{undo_path}\"")), "{html}");
        let (status, html) = page(app, &cookies, &undo_path).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(html.contains("was undone already"), "{html}");
        assert!(html.contains(&format!("href=\"{landed}\"")), "{html}");
        assert!(
            common::form_in(&html, "stage_undo_form").is_none(),
            "{html}"
        );
    });
}

/// With a Live edit since the publish, the button prepares the undo and
/// stops before anything changes: the confirm page then asks the edit as the
/// review page asks a conflict, Skip chosen, Overwrite saying what is lost;
/// choosing Overwrite on the page restores the item.
#[test]
fn the_confirm_page_asks_a_later_live_edit_with_skip_by_default() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let cookies = publisher(app, &owned).await;
        let author = create_user(&app.db, "b432cf").await;
        let at = chrono::Utc::now().timestamp() - 600;
        let stage = create_stage(&app.db, &owned, "b432cf").await;
        let item = insert_item(&app.db, LIVE_STAGE_ID, author, "B432 page, before", at).await;
        add_pending(
            &app.db,
            stage.id,
            item,
            author,
            "B432 page, published",
            at + 1,
        )
        .await;
        let published = owned.publish(publish(app, &cookies, stage.id).await);
        add_revision(&app.db, item, author, "B432 page, later", "later", at + 2).await;

        let undo_path = format!(
            "/admin/content/stages/{}/publishes/{published}/undo",
            stage.id
        );
        let (status, html) = page(app, &cookies, &undo_path).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        let fields = posted_fields(&html, "stage_undo_form");
        let response = post_form(app, &cookies, &undo_path, &fields).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(
            response
                .headers()
                .get("location")
                .and_then(|v| v.to_str().ok()),
            Some(undo_path.as_str()),
            "a decision is asked before anything changes"
        );
        assert_eq!(
            current_title(&app.db, item).await.as_deref(),
            Some("B432 page, later"),
            "nothing changed yet"
        );

        let (status, html) = page(app, &cookies, &undo_path).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        let name = format!("decision:item:{item}");
        let fields = posted_fields(&html, "stage_undo_form");
        assert!(
            fields.contains(&(name.clone(), "skip".to_string())),
            "Skip is chosen: {fields:?}"
        );
        assert!(
            html.contains("Overwrite: "),
            "Overwrite says what is lost: {html}"
        );
        assert!(
            html.contains("1 of these needs a decision before it goes back."),
            "the page says one entry needs a decision: {html}"
        );
        assert!(
            !html.contains("cannot go back now"),
            "the skipped conflict is not counted again as one that cannot go back: {html}"
        );
        let mut fields: Vec<(String, String)> =
            fields.into_iter().filter(|(k, _)| *k != name).collect();
        fields.push((name, "overwrite".to_string()));
        let response = post_form(app, &cookies, &undo_path, &fields).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let landed = response
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        if let Some(id) = landed
            .rsplit('/')
            .next()
            .and_then(|s| Uuid::parse_str(s).ok())
        {
            owned.publish(id);
        }
        assert_eq!(
            current_title(&app.db, item).await.as_deref(),
            Some("B432 page, before"),
            "Overwrite restores the item: landed on {landed}"
        );
    });
}

// =============================================================================
// What Live changed since, and what an undo brings back with it
// =============================================================================

/// The conflict of `review` on `key`, if it asks one.
fn conflict_on<'a>(review: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    review["conflicts"]
        .as_array()
        .and_then(|c| c.iter().find(|c| c["entity_key"] == key))
}

/// Undo `publish_id` as `chosen` is reviewed, expecting it to go through;
/// the undo's own record is owned.
async fn undo_with(
    app: &TestApp,
    owned: &Owned,
    cookies: &str,
    publish_id: Uuid,
    chosen: &[String],
) {
    let review = undo_review(app, cookies, publish_id, chosen).await;
    let (status, outcome) = undo(app, cookies, publish_id, &review, chosen).await;
    assert_eq!(status, StatusCode::OK, "undo: {outcome}");
    let id = outcome["publish_id"]
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
        .unwrap_or_else(|| panic!("the undo's publish record: {outcome}"));
    owned.publish(id);
}

async fn live_alias(pool: &PgPool, id: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT alias FROM url_alias WHERE id = $1 AND stage_id = $2")
        .bind(id)
        .bind(LIVE_STAGE_ID)
        .fetch_optional(pool)
        .await
        .unwrap()
}

async fn live_link(pool: &PgPool, id: Uuid) -> Option<String> {
    sqlx::query_scalar(common::menu_links::sql(
        "SELECT title FROM {links} l WHERE id = $1 AND stage_id = $2",
    ))
    .bind(id)
    .bind(LIVE_STAGE_ID)
    .fetch_optional(pool)
    .await
    .unwrap()
}

/// An alias and a menu link the publish made, edited in place on Live
/// since, are each a `live_modified` conflict of the undo: Skip keeps the
/// edited rows, Overwrite removes them as the publish found Live.
#[test]
fn an_alias_and_a_menu_link_edited_since_are_conflicts() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let cookies = publisher(app, &owned).await;
        let author = create_user(&app.db, "b432ae").await;
        let at = chrono::Utc::now().timestamp() - 600;
        let tag = Uuid::now_v7().simple().to_string();
        let item = insert_item(&app.db, LIVE_STAGE_ID, author, "B432 edited rows", at).await;

        for overwrite in [false, true] {
            let stage = create_stage(&app.db, &owned, "b432ae").await;
            let path = format!("/b432-edited-{overwrite}-{tag}");
            let alias = insert_alias(&app.db, stage.id, &format!("/item/{item}"), &path).await;
            let link = insert_link(&app.db, stage.id, &path, "B432 edited link").await;
            let published = owned.publish(publish(app, &cookies, stage.id).await);
            let later = format!("{path}-later");
            sqlx::query("UPDATE url_alias SET alias = $1 WHERE id = $2")
                .bind(&later)
                .bind(alias)
                .execute(&app.db)
                .await
                .unwrap();
            sqlx::query("UPDATE item SET title = 'B432 edited later' WHERE id = $1")
                .bind(link)
                .execute(&app.db)
                .await
                .unwrap();

            let keys = vec![format!("url_alias:{alias}"), format!("menu_link:{link}")];
            let review = undo_review(app, &cookies, published, &[]).await;
            for key in &keys {
                let conflict = conflict_on(&review, key)
                    .unwrap_or_else(|| panic!("the edit of {key} is a conflict: {review}"));
                assert_eq!(conflict["code"], "live_modified", "{conflict}");
                assert_eq!(conflict["choice"], "skip", "{conflict}");
            }

            let chosen: Vec<String> = if overwrite { keys.clone() } else { vec![] };
            undo_with(app, &owned, &cookies, published, &chosen).await;
            if overwrite {
                assert_eq!(
                    live_alias(&app.db, alias).await,
                    None,
                    "Overwrite removes it"
                );
                assert_eq!(live_link(&app.db, link).await, None, "Overwrite removes it");
            } else {
                assert_eq!(
                    live_alias(&app.db, alias).await,
                    Some(later),
                    "Skip keeps it"
                );
                assert_eq!(
                    live_link(&app.db, link).await.as_deref(),
                    Some("B432 edited later"),
                    "Skip keeps it"
                );
            }
        }
    });
}

/// An alias and a menu link added on Live since to an item the publish made
/// go with that item when the undo removes it, so the item is a
/// `live_modified` conflict: Skip keeps the item with both, Overwrite removes
/// all three.
#[test]
fn an_alias_and_a_menu_link_added_since_to_a_made_item_are_a_conflict() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let cookies = publisher(app, &owned).await;
        let author = create_user(&app.db, "b432ad").await;
        let at = chrono::Utc::now().timestamp() - 600;
        let tag = Uuid::now_v7().simple().to_string();

        for overwrite in [false, true] {
            let stage = create_stage(&app.db, &owned, "b432ad").await;
            let item = insert_item(&app.db, stage.id, author, "B432 added to", at).await;
            let published = owned.publish(publish(app, &cookies, stage.id).await);
            let source = format!("/item/{item}");
            let alias = insert_alias(
                &app.db,
                LIVE_STAGE_ID,
                &source,
                &format!("/b432-added-{overwrite}-{tag}"),
            )
            .await;
            let link = insert_link(&app.db, LIVE_STAGE_ID, &source, "B432 added link").await;

            let key = format!("item:{item}");
            let review = undo_review(app, &cookies, published, &[]).await;
            let conflict = conflict_on(&review, &key)
                .unwrap_or_else(|| panic!("what was added is a conflict: {review}"));
            assert_eq!(conflict["code"], "live_modified", "{conflict}");

            let chosen: Vec<String> = if overwrite { vec![key] } else { vec![] };
            undo_with(app, &owned, &cookies, published, &chosen).await;
            let kept = !overwrite;
            assert_eq!(current_title(&app.db, item).await.is_some(), kept);
            assert_eq!(live_alias(&app.db, alias).await.is_some(), kept);
            assert_eq!(live_link(&app.db, link).await.is_some(), kept);
        }
    });
}

/// A link stored before menu links had a rule for their address (BG100) comes
/// back as it was, though nothing could write it anew.
#[test]
fn an_old_menu_link_no_form_would_take_comes_back() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let cookies = publisher(app, &owned).await;
        let first = format!("/bg100-old-{}", Uuid::now_v7().simple());
        let link = insert_link(&app.db, LIVE_STAGE_ID, &first, "BG100 old link").await;
        // An address of its own: another run of this test may be on the database.
        let old = format!("tel:{link}");
        let mut tx = app.db.begin().await.unwrap();
        sqlx::query("SELECT set_config('trovato.restoring_menu_link', 'on', TRUE)")
            .execute(&mut *tx)
            .await
            .unwrap();
        sqlx::query("UPDATE item SET fields = jsonb_build_object('link', jsonb_build_object('uri', $2::text)) \
             WHERE id = $1",
        )
            .bind(link)
            .bind(&old)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.unwrap();
        let path = || async {
            sqlx::query_scalar::<_, String>(common::menu_links::sql(
                "SELECT path FROM {links} l WHERE id = $1",
            ))
            .bind(link)
            .fetch_optional(&app.db)
            .await
            .unwrap()
        };

        let stage = create_stage(&app.db, &owned, "bg100tel").await;
        let at = chrono::Utc::now().timestamp();
        record_deletion(&app.db, stage.id, "menu_link", link, at).await;
        let published = owned.publish(publish(app, &cookies, stage.id).await);
        assert_eq!(path().await, None);
        owned.publish(undo_clean(app, &cookies, published).await);
        assert_eq!(path().await.as_deref(), Some(old.as_str()));
    });
}

/// A published link is drawn with its page's address of now. Another address for
/// the page is no edit of the link, so the publish is undone without a conflict.
#[test]
fn another_address_for_its_page_is_no_edit_of_a_link() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let cookies = publisher(app, &owned).await;
        let author = create_user(&app.db, "bg15uad").await;
        let at = chrono::Utc::now().timestamp() - 600;
        let tag = Uuid::now_v7().simple().to_string();
        let page = insert_item(&app.db, LIVE_STAGE_ID, author, "BG15u page", at).await;
        let first = format!("/bg15u-first-{tag}");
        let alias = insert_alias(&app.db, LIVE_STAGE_ID, &format!("/item/{page}"), &first).await;
        let stage = create_stage(&app.db, &owned, "bg15uad").await;
        let link = insert_link(&app.db, stage.id, &first, "BG15u link").await;
        let path = || async {
            sqlx::query_scalar::<_, String>(common::menu_links::sql(
                "SELECT path FROM {links} l WHERE id = $1 AND stage_id = $2",
            ))
            .bind(link)
            .bind(LIVE_STAGE_ID)
            .fetch_optional(&app.db)
            .await
            .unwrap()
        };
        let published = owned.publish(publish(app, &cookies, stage.id).await);
        assert_eq!(path().await, Some(first));

        let second = format!("/bg15u-second-{tag}");
        sqlx::query("UPDATE url_alias SET alias = $1 WHERE id = $2")
            .bind(&second)
            .bind(alias)
            .execute(&app.db)
            .await
            .unwrap();
        assert_eq!(path().await, Some(second.clone()));
        let undone = owned.publish(undo_clean(app, &cookies, published).await);
        assert_eq!(path().await, None, "the publish made it");
        owned.publish(undo_clean(app, &cookies, undone).await);
        assert_eq!(path().await, Some(second));
    });
}

/// An item the publish made with its own alias and menu link goes with both
/// when undone, and the undo of that undo brings all three back as they were.
#[test]
fn a_made_item_with_its_alias_and_menu_link_comes_back_with_both() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let cookies = publisher(app, &owned).await;
        let author = create_user(&app.db, "b432mk").await;
        let at = chrono::Utc::now().timestamp() - 600;
        let tag = Uuid::now_v7().simple().to_string();
        let stage = create_stage(&app.db, &owned, "b432mk").await;
        let item = insert_item(&app.db, stage.id, author, "B432 made", at).await;
        let source = format!("/item/{item}");
        let alias = insert_alias(&app.db, stage.id, &source, &format!("/b432-made-{tag}")).await;
        let link = insert_link(&app.db, stage.id, &source, "B432 made link").await;
        let rows = || async {
            let alias: Option<serde_json::Value> = sqlx::query_scalar(
                "SELECT to_jsonb(a) FROM url_alias a WHERE a.id = $1 AND a.stage_id = $2",
            )
            .bind(alias)
            .bind(LIVE_STAGE_ID)
            .fetch_optional(&app.db)
            .await
            .unwrap();
            let link: Option<serde_json::Value> = sqlx::query_scalar(common::menu_links::sql(
                "SELECT to_jsonb(l) FROM {links} l WHERE l.id = $1 AND l.stage_id = $2",
            ))
            .bind(link)
            .bind(LIVE_STAGE_ID)
            .fetch_optional(&app.db)
            .await
            .unwrap();
            (current_title(&app.db, item).await, alias, link)
        };

        let published = owned.publish(publish(app, &cookies, stage.id).await);
        let after = rows().await;
        assert!(
            after.0.is_some() && after.1.is_some() && after.2.is_some(),
            "{after:?}"
        );
        let undone = owned.publish(undo_clean(app, &cookies, published).await);
        assert_eq!(
            rows().await,
            (None, None, None),
            "the undo removes all three"
        );
        owned.publish(undo_clean(app, &cookies, undone).await);
        assert_eq!(
            rows().await,
            after,
            "the undo of the undo brings all three back"
        );
    });
}

/// A child menu link and its parent, both deleted by the publish, come back
/// with the child under its parent, though the child comes back first.
#[test]
fn a_menu_link_comes_back_under_its_parent_whichever_comes_first() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let cookies = publisher(app, &owned).await;
        let at = chrono::Utc::now().timestamp() - 600;
        let tag = Uuid::now_v7().simple().to_string();
        let stage = create_stage(&app.db, &owned, "b432pa").await;
        // The child is made first, so its entry comes first.
        let child = insert_link(
            &app.db,
            LIVE_STAGE_ID,
            &format!("/b432-child-{tag}"),
            "B432 child",
        )
        .await;
        let parent = insert_link(
            &app.db,
            LIVE_STAGE_ID,
            &format!("/b432-parent-{tag}"),
            "B432 parent",
        )
        .await;
        common::menu_links::hang(&app.db, child, Some(parent))
            .await
            .unwrap();
        record_deletion(&app.db, stage.id, "menu_link", child, at).await;
        record_deletion(&app.db, stage.id, "menu_link", parent, at).await;

        let published = owned.publish(publish(app, &cookies, stage.id).await);
        assert_eq!(live_link(&app.db, child).await, None);
        assert_eq!(live_link(&app.db, parent).await, None);
        owned.publish(undo_clean(app, &cookies, published).await);
        let restored: Option<Option<Uuid>> = sqlx::query_scalar(common::menu_links::sql(
            "SELECT parent_id FROM {links} l WHERE id = $1 AND stage_id = $2",
        ))
        .bind(child)
        .bind(LIVE_STAGE_ID)
        .fetch_optional(&app.db)
        .await
        .unwrap();
        assert_eq!(
            restored,
            Some(Some(parent)),
            "the child is back under its parent"
        );
    });
}

/// The stage an undo is prepared on is published only by that undo: a
/// direct publish and a discard of one of its entries are refused, and an
/// undo of a stage changed since it was prepared is refused, all writing
/// nothing.
#[test]
fn a_prepared_undo_stage_goes_only_by_its_undo_as_built() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let cookies = publisher(app, &owned).await;
        let author = create_user(&app.db, "b432gs").await;
        let at = chrono::Utc::now().timestamp() - 600;
        let tag = Uuid::now_v7().simple().to_string();
        let stage = create_stage(&app.db, &owned, "b432gs").await;
        let item = insert_item(&app.db, LIVE_STAGE_ID, author, "B432 guard, before", at).await;
        add_pending(
            &app.db,
            stage.id,
            item,
            author,
            "B432 guard, published",
            at + 1,
        )
        .await;
        let published = owned.publish(publish(app, &cookies, stage.id).await);

        let review = undo_review(app, &cookies, published, &[]).await;
        let undo_stage = review["undo_stage_id"]
            .as_str()
            .and_then(|s| Uuid::parse_str(s).ok())
            .unwrap_or_else(|| panic!("the undo is prepared on a stage: {review}"));

        let (status, stage_review) = api_get(
            app,
            &cookies,
            &format!("/api/v1/stages/{undo_stage}/review"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{stage_review}");
        let (status, body) = api_post(
            app,
            &cookies,
            &format!("/api/v1/stages/{undo_stage}/publish"),
            serde_json::json!({ "fingerprint": stage_review["fingerprint"], "overwrite": [] }),
        )
        .await;
        assert_ne!(
            status,
            StatusCode::OK,
            "a direct publish is refused: {body}"
        );
        assert!(
            body.to_string()
                .contains("published by undoing that publish"),
            "{body}"
        );
        let (status, body) = api_post(
            app,
            &cookies,
            &format!("/api/v1/stages/{undo_stage}/discard"),
            serde_json::json!({ "entity": format!("item:{item}") }),
        )
        .await;
        assert_ne!(status, StatusCode::OK, "a discard is refused: {body}");
        assert_eq!(
            current_title(&app.db, item).await.as_deref(),
            Some("B432 guard, published")
        );

        // Something more on the stage: the undo no longer holds just itself.
        insert_alias(
            &app.db,
            undo_stage,
            &format!("/item/{item}"),
            &format!("/b432-more-{tag}"),
        )
        .await;
        let review = undo_review_get(app, &cookies, published).await;
        let (status, body) = undo(app, &cookies, published, &review, &[]).await;
        assert_ne!(status, StatusCode::OK, "{body}");
        assert!(
            body.to_string()
                .contains("was changed after it was prepared"),
            "{body}"
        );
        assert_eq!(
            current_title(&app.db, item).await.as_deref(),
            Some("B432 guard, published"),
            "a refused undo writes nothing"
        );
        assert_eq!(
            live_alias_of(&app.db, &format!("/b432-more-{tag}")).await,
            0
        );
    });
}

async fn live_alias_of(pool: &PgPool, path: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM url_alias WHERE alias = $1 AND stage_id = $2")
        .bind(path)
        .bind(LIVE_STAGE_ID)
        .fetch_one(pool)
        .await
        .unwrap()
}

/// The undo review `GET`, the confirm page and the read tool's answer
/// prepare nothing; only asking to prepare does.
#[test]
fn looking_at_an_undo_prepares_nothing() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let cookies = publisher(app, &owned).await;
        let author = create_user(&app.db, "b432lk").await;
        let at = chrono::Utc::now().timestamp() - 600;
        let stage = create_stage(&app.db, &owned, "b432lk").await;
        let item = insert_item(&app.db, LIVE_STAGE_ID, author, "B432 look, before", at).await;
        add_pending(
            &app.db,
            stage.id,
            item,
            author,
            "B432 look, published",
            at + 1,
        )
        .await;
        let published = owned.publish(publish(app, &cookies, stage.id).await);

        let review = undo_review_get(app, &cookies, published).await;
        assert_eq!(review["prepared"], false, "{review}");
        assert!(
            review.get("fingerprint").is_none(),
            "no review yet: {review}"
        );
        assert!(
            review["summary"]
                .as_str()
                .is_some_and(|s| s.contains("1 item")),
            "what goes back is said: {review}"
        );
        let (status, html) = page(
            app,
            &cookies,
            &format!(
                "/admin/content/stages/{}/publishes/{published}/undo",
                stage.id
            ),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert_eq!(
            undo_stage_of(&app.db, published).await,
            None,
            "nothing was prepared"
        );

        let review = undo_review(app, &cookies, published, &[]).await;
        assert_eq!(
            undo_stage_of(&app.db, published)
                .await
                .map(|s| s.to_string()),
            review["undo_stage_id"].as_str().map(str::to_string),
            "asking to prepare does"
        );
        let again = undo_review_get(app, &cookies, published).await;
        assert_eq!(again["prepared"], true, "{again}");
        assert_eq!(again["fingerprint"], review["fingerprint"], "{again}");
    });
}

/// An item the publish changed and Live deleted since cannot come back;
/// that is said before the button, and the rest of the undo goes ahead.
#[test]
fn an_item_deleted_on_live_since_is_said_not_to_come_back() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let cookies = publisher(app, &owned).await;
        let author = create_user(&app.db, "b432gp").await;
        let at = chrono::Utc::now().timestamp() - 600;
        let stage = create_stage(&app.db, &owned, "b432gp").await;
        let gone = insert_item(&app.db, LIVE_STAGE_ID, author, "B432 gap, before", at).await;
        add_pending(
            &app.db,
            stage.id,
            gone,
            author,
            "B432 gap, published",
            at + 1,
        )
        .await;
        let kept = insert_item(&app.db, LIVE_STAGE_ID, author, "B432 kept, before", at).await;
        add_pending(
            &app.db,
            stage.id,
            kept,
            author,
            "B432 kept, published",
            at + 1,
        )
        .await;
        let published = owned.publish(publish(app, &cookies, stage.id).await);
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(gone)
            .execute(&app.db)
            .await
            .unwrap();

        let said =
            "was deleted from Live after this publish, so its earlier version cannot come back.";
        let review = undo_review_get(app, &cookies, published).await;
        let gaps = review["cannot_go_back"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        assert_eq!(gaps.len(), 1, "{review}");
        assert!(
            gaps[0]
                .as_str()
                .is_some_and(|g| g.contains("B432 gap") && g.contains(said)),
            "{review}"
        );
        let (_, html) = page(
            app,
            &cookies,
            &format!(
                "/admin/content/stages/{}/publishes/{published}/undo",
                stage.id
            ),
        )
        .await;
        assert!(html.contains(said), "the confirm page says it: {html}");

        undo_with(app, &owned, &cookies, published, &[]).await;
        assert_eq!(current_title(&app.db, gone).await, None);
        assert_eq!(
            current_title(&app.db, kept).await.as_deref(),
            Some("B432 kept, before"),
            "the rest goes back"
        );
    });
}

/// A deleted item comes back with the references other items make to it.
#[test]
fn a_deleted_item_comes_back_with_the_references_to_it() {
    use trovato_kernel::models::CreateItem;
    use trovato_kernel::tap::UserContext;

    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let cookies = publisher(app, &owned).await;
        let tag = &Uuid::now_v7().simple().to_string()[20..];
        let target_type = format!("b432_rt_{tag}");
        let source_type = format!("b432_rs_{tag}");
        for (name, fields) in [
            (&target_type, serde_json::json!([])),
            (
                &source_type,
                serde_json::json!([{ "field_name": "field_ref",
                    "field_type": { "RecordReference": target_type }, "label": "Ref" }]),
            ),
        ] {
            app.cleanup_content_type_on_exit(name);
            app.state
                .content_types()
                .replace(name, name, None, serde_json::json!({ "fields": fields }))
                .await
                .expect("register the type");
        }
        let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
        let create = |item_type: String, fields: serde_json::Value| {
            let admin = admin.clone();
            async move {
                let item = app
                    .state
                    .items()
                    .create(
                        CreateItem {
                            item_type,
                            title: "B432 referenced".to_string(),
                            author_id: Uuid::nil(),
                            status: Some(1),
                            promote: Some(0),
                            sticky: Some(0),
                            fields: Some(fields),
                            stage_id: None,
                            language: None,
                            log: None,
                        },
                        &admin,
                    )
                    .await
                    .expect("create the item");
                let pool = app.db.clone();
                let id = item.id;
                common::defer_cleanup(move || async move {
                    for sql in [
                        "DELETE FROM url_alias WHERE source = '/item/' || $1::text",
                        "DELETE FROM stage_item_revision WHERE item_id = $1",
                        "DELETE FROM item WHERE id = $1",
                    ] {
                        sqlx::query(sql).bind(id).execute(&pool).await.ok();
                    }
                });
                id
            }
        };
        let target = create(target_type.clone(), serde_json::json!({})).await;
        let source = create(
            source_type.clone(),
            serde_json::json!({ "field_ref": target.to_string() }),
        )
        .await;
        let references = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM item_reference WHERE target_id = $1 AND source_id = $2 \
                 AND stage_id = $3",
            )
            .bind(target)
            .bind(source)
            .bind(LIVE_STAGE_ID)
            .fetch_one(&app.db)
            .await
            .unwrap()
        };
        assert_eq!(references().await, 1, "the source refers to the target");

        let stage = create_stage(&app.db, &owned, "b432rf").await;
        // Deleted on the stage after the items were made.
        let at = chrono::Utc::now().timestamp() + 60;
        record_deletion(&app.db, stage.id, "item", target, at).await;
        let published = owned.publish(publish(app, &cookies, stage.id).await);
        assert_eq!(references().await, 0, "the reference goes with the target");
        owned.publish(undo_clean(app, &cookies, published).await);
        assert!(
            current_title(&app.db, target).await.is_some(),
            "the target is back"
        );
        assert_eq!(references().await, 1, "and the reference to it");
    });
}

/// Erasing an account removes what a publish record kept of its content:
/// the item it wrote that the publish deleted no longer comes back, and the
/// record names the account nowhere.
#[test]
fn an_erased_account_leaves_nothing_in_a_publish_record() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let cookies = publisher(app, &owned).await;
        let erased = create_user(&app.db, "b432er").await;
        let at = chrono::Utc::now().timestamp() - 600;
        let stage = create_stage(&app.db, &owned, "b432er").await;
        let item = insert_item(&app.db, LIVE_STAGE_ID, erased, "B432 erased author", at).await;
        record_deletion(&app.db, stage.id, "item", item, at + 30).await;
        let published = owned.publish(publish(app, &cookies, stage.id).await);
        let kept = || async {
            sqlx::query_scalar::<_, String>("SELECT undo::text FROM stage_publish WHERE id = $1")
                .bind(published)
                .fetch_one(&app.db)
                .await
                .unwrap()
        };
        assert!(
            kept().await.contains(&erased.to_string()),
            "the record keeps the author"
        );

        assert!(
            trovato_kernel::models::User::delete(&app.db, erased)
                .await
                .expect("erase the account")
        );
        let text = kept().await;
        assert!(!text.contains(&erased.to_string()), "{text}");
        assert!(!text.contains("B432 erased author"), "{text}");

        owned.publish(undo_clean(app, &cookies, published).await);
        assert_eq!(
            current_title(&app.db, item).await,
            None,
            "the item stays gone"
        );
    });
}

// =============================================================================
// CLI, end to end
// =============================================================================

fn repo_root() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl Ran {
    fn all(&self) -> String {
        format!(
            "exit {:?}\n--- stdout\n{}--- stderr\n{}",
            self.code, self.stdout, self.stderr
        )
    }
}

/// Run `trovato <args>` against `database_url` with a clean environment.
async fn trovato(database_url: &str, args: &[&str]) -> Ran {
    let work = tempfile::tempdir().expect("a work directory");
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
        .env_clear()
        .current_dir(work.path())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", database_url)
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "5")
        .env("RUST_LOG", "warn")
        .env("TEMPLATES_DIR", repo_root().join("templates"))
        .env("STATIC_DIR", repo_root().join("static"))
        .env("UPLOADS_DIR", work.path().join("uploads"))
        .env("THEMES_DIR", work.path().join("themes"))
        .env("PLUGINS_DIR", work.path().join("plugins"))
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .output()
        .await
        .expect("run trovato");
    Ran {
        code: out.status.code(),
        stdout: String::from_utf8_lossy(&out.stdout).to_string(),
        stderr: String::from_utf8_lossy(&out.stderr).to_string(),
    }
}

/// `trovato stage undo` without a fingerprint shows what goes back and
/// undoes nothing, `--review --json` gives the fingerprint, the undo with it
/// returns Live to before the publish, the publish list says "undone by",
/// and `trovato stage prune-publishes` deletes only records older than the
/// days given. Against a scratch database: pruning reaches every record.
#[test]
fn the_cli_undoes_a_publish_and_prunes_old_records() {
    run_test(async {
        let db = trovato_test_utils::ScratchDb::create("b432_undo_cli").await;
        trovato_kernel::db::run_migrations(db.pool())
            .await
            .expect("migrate the scratch database");
        let url = db.url();
        let pool = db.pool();
        // The scratch database goes with everything in it: nothing to register.
        let owned = Owned::default();
        let seed = seed(pool, &owned, "b432cli").await;
        let machine: String =
            sqlx::query_scalar("SELECT machine_name FROM stage_config WHERE tag_id = $1")
                .bind(seed.stage)
                .fetch_one(pool)
                .await
                .unwrap();
        let before = live_snapshot(pool, &seed).await;

        let ran = trovato(&url, &["stage", "review", &machine, "--json"]).await;
        assert_eq!(ran.code, Some(0), "{}", ran.all());
        let review: serde_json::Value = serde_json::from_str(&ran.stdout).expect("JSON review");
        let fingerprint = review["fingerprint"].as_str().unwrap().to_string();
        let ran = trovato(
            &url,
            &["stage", "publish", &machine, "--fingerprint", &fingerprint],
        )
        .await;
        assert_eq!(ran.code, Some(0), "{}", ran.all());
        let published: Uuid =
            sqlx::query_scalar("SELECT id FROM stage_publish WHERE stage_id = $1")
                .bind(seed.stage)
                .fetch_one(pool)
                .await
                .unwrap();
        let after = live_snapshot(pool, &seed).await;
        assert_ne!(after, before);
        let id = published.to_string();

        // No fingerprint: the sentence and the review, nothing undone.
        let ran = trovato(&url, &["stage", "undo", &id]).await;
        assert_ne!(ran.code, Some(0), "{}", ran.all());
        assert!(
            ran.stdout.contains("return to their earlier version")
                || ran.stdout.contains("returns to its earlier version"),
            "the sentence says what goes back: {}",
            ran.all()
        );
        assert!(ran.all().contains("--fingerprint"), "{}", ran.all());
        assert_eq!(live_snapshot(pool, &seed).await, after);

        let ran = trovato(&url, &["stage", "undo", &id, "--review", "--json"]).await;
        assert_eq!(ran.code, Some(0), "{}", ran.all());
        let review: serde_json::Value = serde_json::from_str(&ran.stdout).expect("JSON review");
        let fingerprint = review["fingerprint"].as_str().unwrap().to_string();
        assert_eq!(
            live_snapshot(pool, &seed).await,
            after,
            "a review writes no Live row"
        );

        let ran = trovato(&url, &["stage", "undo", &id, "--fingerprint", &fingerprint]).await;
        assert_eq!(ran.code, Some(0), "{}", ran.all());
        assert!(ran.stdout.contains("Undid publish"), "{}", ran.all());
        assert_eq!(live_snapshot(pool, &seed).await, before);

        let ran = trovato(&url, &["stage", "publishes", &machine]).await;
        assert_eq!(ran.code, Some(0), "{}", ran.all());
        assert!(ran.stdout.contains("undone by"), "{}", ran.all());

        // A second undo of the same publish is refused.
        let ran = trovato(&url, &["stage", "undo", &id, "--fingerprint", &fingerprint]).await;
        assert_ne!(ran.code, Some(0), "{}", ran.all());
        assert!(ran.all().contains("undone already"), "{}", ran.all());

        // Prune: only the record made to look 40 days old goes.
        let old = chrono::Utc::now().timestamp() - 40 * 86_400;
        sqlx::query("UPDATE stage_publish SET started = $2, finished = $2 WHERE id = $1")
            .bind(published)
            .bind(old)
            .execute(pool)
            .await
            .unwrap();
        let records: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM stage_publish")
            .fetch_one(pool)
            .await
            .unwrap();
        let ran = trovato(&url, &["stage", "prune-publishes", "--older-than", "30"]).await;
        assert_eq!(ran.code, Some(0), "{}", ran.all());
        assert!(
            ran.stdout.contains("Deleted 1 publish record"),
            "{}",
            ran.all()
        );
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM stage_publish")
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(left, records - 1);
        let gone: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM stage_publish WHERE id = $1")
            .bind(published)
            .fetch_one(pool)
            .await
            .unwrap();
        assert_eq!(gone, 0);
    });
}

/// A page the publish made, with an alias and a menu link through that alias
/// it made too. The alias or the link is edited on Live since, and the undo
/// is asked to Overwrite the page and Skip the edited row. Deleting the page
/// would take that row with it, so the page's deletion is held back too:
/// the row the editor skipped stays as it was edited, the page it leads to
/// stays, and the review says so. The alias a kept link goes through stays
/// with it, though nobody changed it.
#[test]
fn a_skipped_alias_or_menu_link_holds_the_deletion_of_its_item() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let cookies = publisher(app, &owned).await;
        let author = create_user(&app.db, "b400fsk").await;
        let at = chrono::Utc::now().timestamp() - 600;
        let tag = Uuid::now_v7().simple().to_string();

        for edited in ["url_alias", "menu_link"] {
            let stage = create_stage(&app.db, &owned, "b400fsk").await;
            let item = insert_item(&app.db, stage.id, author, "B400f page", at).await;
            let path = format!("/b400f-{edited}-{tag}");
            let alias = insert_alias(&app.db, stage.id, &format!("/item/{item}"), &path).await;
            let link = insert_link(&app.db, stage.id, &path, "B400f link").await;
            let published = owned.publish(publish(app, &cookies, stage.id).await);

            let later = format!("{path}-later");
            let (sql, value, id) = if edited == "url_alias" {
                (
                    "UPDATE url_alias SET alias = $1 WHERE id = $2",
                    later.as_str(),
                    alias,
                )
            } else {
                (
                    "UPDATE item SET title = $1 WHERE id = $2",
                    "B400f edited",
                    link,
                )
            };
            sqlx::query(sql)
                .bind(value)
                .bind(id)
                .execute(&app.db)
                .await
                .unwrap();

            let item_key = format!("item:{item}");
            let row_key = format!("{edited}:{id}");
            let chosen = vec![item_key.clone()];
            let review = undo_review(app, &cookies, published, &chosen).await;
            let conflict = conflict_on(&review, &row_key)
                .unwrap_or_else(|| panic!("the edit of {row_key} is a conflict: {review}"));
            assert_eq!(conflict["choice"], "skip", "{conflict}");

            undo_with(app, &owned, &cookies, published, &chosen).await;
            if edited == "url_alias" {
                assert_eq!(
                    live_alias(&app.db, alias).await,
                    Some(later),
                    "Skip keeps the alias"
                );
            } else {
                assert_eq!(
                    live_link(&app.db, link).await.as_deref(),
                    Some("B400f edited"),
                    "Skip keeps the menu link"
                );
                assert_eq!(
                    live_alias(&app.db, alias).await,
                    Some(path),
                    "the alias the kept link goes through stays"
                );
            }
            assert!(
                current_title(&app.db, item).await.is_some(),
                "the page the kept {edited} leads to stays"
            );
            let said =
                review["conflicts"].as_array().unwrap().iter().find(|c| {
                    c["entity_key"] == item_key.as_str() && c["code"] == "needed_by_skipped"
                });
            assert!(
                said.is_some(),
                "the review says the page's deletion is held: {review}"
            );
        }
    });
}

/// Skipping an item's deletion keeps its alias and menu link too, though the
/// undo's stage recorded their deletions separately (B400f, Jeremy's rule 3):
/// a publish made a page, its alias and its menu link, the page was edited on
/// Live since, and the undo skips the page.
#[test]
fn skipping_a_pages_deletion_keeps_its_alias_and_menu_link() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let cookies = publisher(app, &owned).await;
        let author = create_user(&app.db, "b400fpg").await;
        let at = chrono::Utc::now().timestamp() - 600;
        let tag = Uuid::now_v7().simple().to_string();
        let stage = create_stage(&app.db, &owned, "b400fpg").await;
        let item = insert_item(&app.db, stage.id, author, "B400f page", at).await;
        let path = format!("/b400f-kept-{tag}");
        let source = format!("/item/{item}");
        let alias = insert_alias(&app.db, stage.id, &source, &path).await;
        let link = insert_link(&app.db, stage.id, &source, "B400f link").await;
        let through = insert_link(&app.db, stage.id, &path, "B400f through").await;
        let published = owned.publish(publish(app, &cookies, stage.id).await);
        add_revision(
            &app.db,
            item,
            author,
            "B400f edited",
            "B400f edited",
            at + 700,
        )
        .await;

        let review = undo_review(app, &cookies, published, &[]).await;
        assert!(
            conflict_on(&review, &format!("item:{item}")).is_some(),
            "the edited page is a conflict: {review}"
        );
        undo_with(app, &owned, &cookies, published, &[]).await;
        assert_eq!(
            current_title(&app.db, item).await.as_deref(),
            Some("B400f edited"),
            "Skip keeps the page"
        );
        assert_eq!(
            live_alias(&app.db, alias).await,
            Some(path),
            "and its alias"
        );
        for (id, title) in [(link, "B400f link"), (through, "B400f through")] {
            assert_eq!(
                live_link(&app.db, id).await.as_deref(),
                Some(title),
                "and its menu links"
            );
        }
        // The review says why each of them stays.
        let held = review["held_back"].as_array().unwrap();
        for key in [
            format!("deletion:url_alias:{alias}"),
            format!("deletion:menu_link:{link}"),
            format!("deletion:menu_link:{through}"),
        ] {
            let entry = held.iter().find(|h| h["key"] == key.as_str());
            assert_eq!(
                entry.map(|h| &h["reason"]),
                Some(&serde_json::json!("depends_on_skipped")),
                "{key}: {review}"
            );
        }
    });
}

/// An undo puts a menu link back under its parent only when that parent is on
/// Live or on the undo's own stage (B400f, Jeremy's rule 2). Here the parent
/// is on a second undo's stage: the link comes back at the top level, never on
/// Live under a parent Live does not have.
#[test]
fn a_link_does_not_come_back_under_a_parent_on_another_stage() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let cookies = publisher(app, &owned).await;
        let tag = Uuid::now_v7().simple().to_string();
        let a = create_stage(&app.db, &owned, "b400fpa").await;
        let parent = insert_link(&app.db, a.id, &format!("/b400f-p-{tag}"), "B400f parent").await;
        let publish_a = owned.publish(publish(app, &cookies, a.id).await);
        let b = create_stage(&app.db, &owned, "b400fpb").await;
        let child = insert_link(&app.db, b.id, &format!("/b400f-c-{tag}"), "B400f child").await;
        common::menu_links::hang(&app.db, child, Some(parent))
            .await
            .unwrap();
        let publish_b = owned.publish(publish(app, &cookies, b.id).await);
        // Undo both, the child first; prepare the undo of the parent's undo
        // without carrying it out; and undo the child's undo.
        let undo_b = owned.publish(undo_clean(app, &cookies, publish_b).await);
        let undo_a = owned.publish(undo_clean(app, &cookies, publish_a).await);
        undo_review(app, &cookies, undo_a, &[]).await;
        owned.publish(undo_clean(app, &cookies, undo_b).await);
        let row: (Option<Uuid>, Uuid) = sqlx::query_as(common::menu_links::sql(
            "SELECT parent_id, stage_id FROM {links} l WHERE id = $1",
        ))
        .bind(child)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(
            row,
            (None, LIVE_STAGE_ID),
            "the child is on Live, at the top"
        );
    });
}
