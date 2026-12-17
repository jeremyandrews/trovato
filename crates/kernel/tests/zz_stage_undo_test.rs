#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Undo a whole stage publish (B432), through the JSON API a client uses:
//! `GET /api/v1/stage-publishes/{id}/undo-review` and
//! `POST /api/v1/stage-publishes/{id}/undo`.
//!
//! One seeded stage overwrites a Live item (a pending revision), creates an
//! item, deletes a Live item that has a Live alias and a Live menu link, and
//! moves a Live alias to a new path (the old row deleted, a new one staged).
//! After the publish and its undo, Live is what it was before the publish,
//! compared as a snapshot of every touched row, ids included; the undo of the
//! undo gives the state after the publish back.
//!
//! A Live edit made after the publish is a `live_modified` conflict of the
//! undo: Skip keeps it, Overwrite restores what was there before. A stale
//! undo review is refused and changes nothing, a user without `publish
//! stages` is refused, and a publish whose stage was deleted is undone all
//! the same.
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

/// The undo review of `publish_id` with `overwrite`.
async fn undo_review(
    app: &TestApp,
    cookies: &str,
    publish_id: Uuid,
    overwrite: &[String],
) -> serde_json::Value {
    let query: String = overwrite
        .iter()
        .map(|k| format!("overwrite={}", urlencode(k)))
        .collect::<Vec<_>>()
        .join("&");
    let path = if query.is_empty() {
        format!("/api/v1/stage-publishes/{publish_id}/undo-review")
    } else {
        format!("/api/v1/stage-publishes/{publish_id}/undo-review?{query}")
    };
    let (status, review) = api_get(app, cookies, &path).await;
    assert_eq!(status, StatusCode::OK, "undo review: {review}");
    review
}

fn urlencode(value: &str) -> String {
    url::form_urlencoded::byte_serialize(value.as_bytes()).collect()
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
                "DELETE FROM menu_link WHERE stage_id = ANY($1)",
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
    sqlx::query(
        "INSERT INTO users (id, name, pass, mail, status, is_admin) VALUES ($1, $2, 'test', $3, 1, false)",
    )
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
    sqlx::query(
        "INSERT INTO menu_link (id, menu_name, path, title, stage_id, created, changed) \
         VALUES ($1, 'main', $2, $3, $4, $5, $5)",
    )
    .bind(id)
    .bind(path)
    .bind(title)
    .bind(stage)
    .bind(now)
    .execute(pool)
    .await
    .expect("create menu link");
    let cleanup_pool = pool.clone();
    common::defer_cleanup(move || async move {
        sqlx::query("DELETE FROM menu_link WHERE id = $1")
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
    let links: Vec<serde_json::Value> = sqlx::query_scalar(
        "SELECT to_jsonb(l) FROM menu_link l WHERE l.stage_id = $1 AND l.path = ANY($2) ORDER BY l.id",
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

async fn publisher(app: &TestApp) -> String {
    common::user_holding(app, "b432pub", &["publish stages", "use stages"])
        .await
        .1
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
        let cookies = publisher(app).await;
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
        let cookies = publisher(app).await;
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
        let cookies = publisher(app).await;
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
                .unwrap_or(None);
        assert_eq!(undone_by, None, "a refused undo is not recorded");
    });
}

/// Without `publish stages`, the undo review and the undo are refused.
#[test]
fn undo_needs_publish_stages() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let cookies = publisher(app).await;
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

        let (_, reader) = common::user_holding(app, "b432rd", &["use stages"]).await;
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
        let cookies = publisher(app).await;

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
/// goes back and has one button; the undo lands on its own result page,
/// which offers undo again; the original says it was undone, and its undo
/// page links the undo instead of offering a second one.
#[test]
fn the_screens_undo_a_publish_in_one_step_when_clean() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let seed = seed(&app.db, &owned, "b432sc").await;
        let cookies = publisher(app).await;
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
        assert!(
            html.contains("Nothing changed on Live since the publish."),
            "{html}"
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

/// With a Live edit since the publish, the confirm page asks it as the
/// review page asks a conflict, Skip chosen, Overwrite saying what is lost;
/// choosing Overwrite on the page restores the item.
#[test]
fn the_confirm_page_asks_a_later_live_edit_with_skip_by_default() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(&app.db);
        let cookies = publisher(app).await;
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
            html.contains("1 of these changed on Live after the publish and needs a decision."),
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
