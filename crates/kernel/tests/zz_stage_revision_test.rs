#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! An edit in a stage is a stage revision of the item (B441).
//!
//! Editing a Live item with the session in stage S writes one revision of
//! that same item, made in S and pointed at by S's pending revision pointer
//! (`stage_item_revision`). Live is untouched until S publishes; publishing
//! makes that revision the item's current one, on the same item id.
//!
//! Every test seeds its own stage, items and users and asserts only on those
//! rows, by id: other tests in this binary publish at the same time. Cleanup
//! is deferred so it runs when an assertion fails.
//!
//! Named to sort after every other kernel test target, so adding it does not
//! move any existing kernel target to a different CI shard.
//!
//! Requires Postgres and Redis; runs in CI.

use axum::body::Body;
use axum::http::{Request, StatusCode};
use sqlx::PgPool;
use uuid::Uuid;

mod common;
use common::menu_links::{self, Link};
use common::{TestApp, defer_cleanup, run_test, shared_app};

use trovato_kernel::gather::types::GatherQuery;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItem, Item, UpdateItem};
use trovato_kernel::stage::review::resolution_from;
use trovato_kernel::stage::{ConflictResolution, ConflictType};
use trovato_kernel::tap::UserContext;

// =============================================================================
// Fixture
// =============================================================================

fn unique() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

/// A stage, removed with everything on it when the test ends.
async fn stage(app: &TestApp, prefix: &str) -> Uuid {
    let id = common::create_test_stage(app, prefix).await;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM stage_item_revision WHERE stage_id = $1",
            "DELETE FROM stage_deletion WHERE stage_id = $1",
            "DELETE FROM url_alias WHERE stage_id = $1",
            "DELETE FROM item WHERE kind = 7 AND stage_id = $1",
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

/// An administrator, logged in: their id and session cookies.
async fn admin(app: &TestApp, prefix: &str) -> (Uuid, String) {
    let name = common::username(prefix);
    let cookies = app
        .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let id = common::user_id_of(app, &name).await;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    (id, cookies)
}

/// The service user for `id`, an administrator.
fn editor(id: Uuid) -> UserContext {
    UserContext::administrator(id, vec!["administer site".to_string()])
}

/// A published page titled `title` on `stage` by `author`, deleted at the end.
async fn page(app: &TestApp, stage: Uuid, author: Uuid, title: &str) -> Item {
    let item = Item::create(
        &app.db,
        CreateItem {
            item_type: "page".to_string(),
            title: title.to_string(),
            author_id: author,
            status: Some(1),
            promote: None,
            sticky: None,
            fields: Some(serde_json::json!({})),
            stage_id: Some(stage),
            language: Some("en".to_string()),
            log: None,
        },
    )
    .await
    .expect("create item");
    let pool = app.db.clone();
    let id = item.id;
    defer_cleanup(move || async move {
        let _ = sqlx::query(common::comments::REMOVE_ON)
            .bind(id)
            .execute(&pool)
            .await;
        common::remove_translations(&pool, id).await;
        let _ = Item::delete(&pool, id).await;
    });
    item
}

/// An edit that changes the title only.
fn retitle(title: &str) -> UpdateItem {
    UpdateItem {
        title: Some(title.to_string()),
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

/// What an edit in a stage must leave alone on the item row.
#[derive(Debug, PartialEq, Eq)]
struct LiveRow {
    title: String,
    current_revision_id: Option<Uuid>,
    changed: i64,
    status: i16,
    fields: serde_json::Value,
    stage_id: Uuid,
    search_vector: Option<String>,
}

async fn live_row(pool: &PgPool, id: Uuid) -> LiveRow {
    let row: (
        String,
        Option<Uuid>,
        i64,
        i16,
        serde_json::Value,
        Uuid,
        Option<String>,
    ) = sqlx::query_as(
        "SELECT title, current_revision_id, changed, status, fields, stage_id, \
         search_vector::text FROM item WHERE id = $1",
    )
    .bind(id)
    .fetch_one(pool)
    .await
    .expect("read the item row");
    LiveRow {
        title: row.0,
        current_revision_id: row.1,
        changed: row.2,
        status: row.3,
        fields: row.4,
        stage_id: row.5,
        search_vector: row.6,
    }
}

/// The pending pointer of `stage` for `item`: (revision, base revision).
async fn pointer(pool: &PgPool, stage: Uuid, item: Uuid) -> Option<(Uuid, Option<Uuid>)> {
    sqlx::query_as(
        "SELECT revision_id, base_revision_id FROM stage_item_revision \
         WHERE stage_id = $1 AND item_id = $2",
    )
    .bind(stage)
    .bind(item)
    .fetch_optional(pool)
    .await
    .expect("read the pending pointer")
}

/// Revision `id`: (item, stage made in, title).
async fn revision(pool: &PgPool, id: Uuid) -> Option<(Uuid, Option<Uuid>, String)> {
    sqlx::query_as("SELECT item_id, stage_id, title FROM item_revision WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
        .expect("read the revision")
}

async fn revision_count(pool: &PgPool, item: Uuid) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM item_revision WHERE item_id = $1")
        .bind(item)
        .fetch_one(pool)
        .await
        .expect("count revisions")
}

async fn body_of(response: axum::response::Response) -> (StatusCode, String) {
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

async fn get(app: &TestApp, path: &str, cookies: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(path)
                .header("x-forwarded-for", common::test_ip_for(cookies))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    body_of(response).await
}

/// A CSRF token for this session, from a page that carries one.
async fn csrf(app: &TestApp, cookies: &str) -> String {
    let (_, html) = get(app, "/user/profile", cookies).await;
    let pos = html.find("csrf-token").expect("csrf-token meta tag");
    let start = html[pos..].find("content=\"").map(|p| pos + p + 9).unwrap();
    let end = html[start..].find('"').map(|p| start + p).unwrap();
    html[start..end].to_string()
}

/// Make `stage` the session's active stage (`None` is Live).
async fn switch(app: &TestApp, cookies: &str, stage: Option<Uuid>) {
    let request = Request::post("/admin/stage/switch")
        .header("content-type", "application/json")
        .header("x-forwarded-for", common::test_ip_for(cookies))
        .header("x-csrf-token", csrf(app, cookies).await);
    let body = serde_json::json!({ "stage_id": stage.map(|s| s.to_string()) }).to_string();
    let status = app
        .request_with_cookies(request.body(Body::from(body)).unwrap(), cookies)
        .await
        .status();
    assert_eq!(status, StatusCode::OK, "switching to {stage:?}");
}

/// What `cookies` reads of `item` on its page, its edit form and the JSON
/// item API: whether each shows `title`.
async fn reads(app: &TestApp, cookies: &str, item: Uuid, title: &str) -> [bool; 3] {
    let (status, page) = get(app, &format!("/item/{item}"), cookies).await;
    assert_eq!(status, StatusCode::OK, "item page: {page}");
    let edit = if cookies.is_empty() {
        false
    } else {
        let (status, form) = get(app, &format!("/item/{item}/edit"), cookies).await;
        assert_eq!(status, StatusCode::OK, "edit form");
        form.contains(title)
    };
    let (status, json) = get(app, &format!("/api/v1/item/{item}"), cookies).await;
    let api = if status == StatusCode::OK {
        let json: serde_json::Value = serde_json::from_str(&json).unwrap();
        json["title"] == title
    } else {
        false
    };
    [page.contains(title), edit, api]
}

/// A stored, stage-aware gather over pages whose title contains `marker`.
async fn gather_for(app: &TestApp, marker: &str) -> String {
    let query_id = format!("b441_{}", unique());
    let query: GatherQuery = serde_json::from_value(serde_json::json!({
        "query_id": query_id,
        "label": "B441 stage revisions",
        "definition": {
            "base_table": "item",
            "item_type": "page",
            "stage_aware": true,
            "filters": [{ "field": "title", "operator": "contains", "value": marker }],
            "sorts": [{ "field": "title", "direction": "asc", "nulls": null }]
        },
        "display": { "format": "table", "items_per_page": 10 },
        "plugin": "core"
    }))
    .expect("gather deserializes");
    app.state
        .gather()
        .register_query(query)
        .await
        .expect("register gather");
    let pool = app.db.clone();
    let id = query_id.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM gather_query WHERE query_id = $1")
            .bind(&id)
            .execute(&pool)
            .await;
    });
    query_id
}

/// The titles a stored gather gives `cookies`, by row id.
async fn gather_titles(
    app: &TestApp,
    query_id: &str,
    cookies: &str,
    stage: Option<Uuid>,
) -> Vec<(String, String)> {
    let mut path = format!("/api/v1/query/{query_id}/execute");
    if let Some(stage) = stage {
        path.push_str(&format!("?stage={stage}"));
    }
    let (status, body) = get(app, &path, cookies).await;
    assert_eq!(status, StatusCode::OK, "the gather runs: {body}");
    let json: serde_json::Value = serde_json::from_str(&body).unwrap();
    json["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["id"].as_str().unwrap_or_default().to_string(),
                r["title"].as_str().unwrap_or_default().to_string(),
            )
        })
        .collect()
}

// =============================================================================
// Writes
// =============================================================================

/// An edit of a Live item with the session in S writes one revision made in
/// S and points S at it; the item row, its current revision, its search
/// vector and what an anonymous visitor sees stay as they were.
#[test]
fn an_edit_in_a_stage_writes_one_stage_revision_and_leaves_live_alone() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441w").await;
        let (user, _) = admin(app, "b441w").await;
        let marker = unique();
        let item = page(app, LIVE_STAGE_ID, user, &format!("b441 live {marker}")).await;
        let before = live_row(&app.db, item.id).await;
        let revisions_before = revision_count(&app.db, item.id).await;

        let saved = app
            .state
            .items()
            .update_in_stage(
                item.id,
                retitle(&format!("b441 staged {marker}")),
                s,
                &editor(user),
            )
            .await
            .expect("the stage save succeeds")
            .expect("the item is there");
        assert_eq!(saved.id, item.id, "the save is of the same item");

        assert_eq!(
            revision_count(&app.db, item.id).await,
            revisions_before + 1,
            "one new revision"
        );
        let (pending, base) = pointer(&app.db, s, item.id)
            .await
            .expect("S points at its revision");
        assert_eq!(base, item.current_revision_id, "based on Live's revision");
        assert_eq!(
            revision(&app.db, pending).await,
            Some((item.id, Some(s), format!("b441 staged {marker}"))),
            "the revision is of the item, made in S"
        );
        assert_eq!(
            live_row(&app.db, item.id).await,
            before,
            "Live is untouched"
        );
        let other_rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE item_group_id = $1 AND id <> $1")
                .bind(item.id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(other_rows, 0, "no second row of the item's group");

        let (status, html) = get(app, &format!("/item/{}", item.id), "").await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains(&format!("b441 live {marker}")), "{html}");
        assert!(!html.contains(&format!("b441 staged {marker}")));
    });
}

/// Two saves in S leave S pointing at the second; the first stays as
/// history, and the base stays the revision S started from.
#[test]
fn two_saves_in_a_stage_point_at_the_second_and_keep_the_first() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441t").await;
        let (user, _) = admin(app, "b441t").await;
        let item = page(app, LIVE_STAGE_ID, user, "b441 twice").await;
        let items = app.state.items();
        items
            .update_in_stage(item.id, retitle("b441 first"), s, &editor(user))
            .await
            .unwrap();
        let (first, base) = pointer(&app.db, s, item.id).await.unwrap();
        items
            .update_in_stage(item.id, retitle("b441 second"), s, &editor(user))
            .await
            .unwrap();
        let (second, base_after) = pointer(&app.db, s, item.id).await.unwrap();
        assert_ne!(first, second);
        assert_eq!(base_after, base, "the base is set on the first edit only");
        assert_eq!(
            revision(&app.db, second).await.map(|r| r.2),
            Some("b441 second".to_string())
        );
        assert_eq!(
            revision(&app.db, first).await.map(|r| r.2),
            Some("b441 first".to_string()),
            "the first stays as history"
        );
        assert_eq!(
            live_row(&app.db, item.id).await.title,
            "b441 twice",
            "Live is untouched"
        );
    });
}

// =============================================================================
// Reads
// =============================================================================

/// In S the item page, the edit form and the JSON item API show S's
/// revision; on Live, in another stage T, and to an anonymous visitor they
/// show the current revision.
#[test]
fn reads_in_the_stage_show_its_revision_and_elsewhere_the_current_one() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441r").await;
        let t = stage(app, "b441rt").await;
        let (user, cookies) = admin(app, "b441r").await;
        let marker = unique();
        let live_title = format!("b441 read live {marker}");
        let staged_title = format!("b441 read staged {marker}");
        let item = page(app, LIVE_STAGE_ID, user, &live_title).await;
        app.state
            .items()
            .update_in_stage(item.id, retitle(&staged_title), s, &editor(user))
            .await
            .unwrap();

        switch(app, &cookies, Some(s)).await;
        assert_eq!(
            reads(app, &cookies, item.id, &staged_title).await,
            [true, true, true],
            "in S: page, edit form and API show S's revision"
        );
        assert_eq!(
            app.state
                .items()
                .load_in_stage(item.id, Some(s))
                .await
                .unwrap()
                .map(|i| i.title),
            Some(staged_title.clone())
        );

        switch(app, &cookies, Some(t)).await;
        assert_eq!(
            reads(app, &cookies, item.id, &live_title).await,
            [true, true, true],
            "in T: the current revision"
        );
        switch(app, &cookies, None).await;
        assert_eq!(
            reads(app, &cookies, item.id, &live_title).await,
            [true, true, true],
            "on Live: the current revision"
        );
        let anonymous = reads(app, "", item.id, &staged_title).await;
        assert_eq!(
            anonymous,
            [false, false, false],
            "an anonymous visitor never sees S's revision"
        );
    });
}

/// A gather viewed in S shows S's revision for the items it changed; on
/// Live, and to an anonymous visitor naming S, it shows the current one.
#[test]
fn a_gather_in_the_stage_shows_its_revision_and_live_gathers_do_not() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441g").await;
        let (user, cookies) = admin(app, "b441g").await;
        let marker = format!("g{}", unique());
        let item = page(app, LIVE_STAGE_ID, user, &format!("b441 {marker} live")).await;
        let untouched = page(app, LIVE_STAGE_ID, user, &format!("b441 {marker} other")).await;
        app.state
            .items()
            .update_in_stage(
                item.id,
                retitle(&format!("b441 {marker} staged")),
                s,
                &editor(user),
            )
            .await
            .unwrap();
        let query_id = gather_for(app, &marker).await;

        let staged = gather_titles(app, &query_id, &cookies, Some(s)).await;
        assert!(
            staged.contains(&(item.id.to_string(), format!("b441 {marker} staged"))),
            "{staged:?}"
        );
        assert!(
            staged.contains(&(untouched.id.to_string(), format!("b441 {marker} other"))),
            "{staged:?}"
        );
        let live = gather_titles(app, &query_id, &cookies, None).await;
        assert!(
            live.contains(&(item.id.to_string(), format!("b441 {marker} live"))),
            "{live:?}"
        );
        let anonymous = gather_titles(app, &query_id, "", Some(s)).await;
        assert!(
            anonymous.contains(&(item.id.to_string(), format!("b441 {marker} live"))),
            "{anonymous:?}"
        );
        assert!(
            !anonymous.iter().any(|(_, t)| t.contains("staged")),
            "{anonymous:?}"
        );
    });
}

/// Search reads Live: a word only S's revision has finds nothing, for an
/// anonymous visitor and for an editor in S alike.
#[test]
fn search_never_finds_a_pending_revision() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441s").await;
        let (user, cookies) = admin(app, "b441s").await;
        let word = format!("zq{}", unique());
        let item = page(app, LIVE_STAGE_ID, user, "b441 search live").await;
        app.state
            .items()
            .update_in_stage(
                item.id,
                retitle(&format!("b441 search {word}")),
                s,
                &editor(user),
            )
            .await
            .unwrap();
        switch(app, &cookies, Some(s)).await;
        for who in ["", cookies.as_str()] {
            let (status, body) = get(app, &format!("/api/v1/search?q={word}"), who).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            assert!(!body.contains(&item.id.to_string()), "{body}");
        }
    });
}

/// The admin content list in S shows S's version of an item it changed.
#[test]
fn the_admin_content_list_in_the_stage_shows_its_version() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441l").await;
        let (user, cookies) = admin(app, "b441l").await;
        let marker = unique();
        let item = page(
            app,
            LIVE_STAGE_ID,
            user,
            &format!("b441 list live {marker}"),
        )
        .await;
        app.state
            .items()
            .update_in_stage(
                item.id,
                retitle(&format!("b441 list staged {marker}")),
                s,
                &editor(user),
            )
            .await
            .unwrap();
        let path = format!("/admin/content?q={marker}");
        let (_, live) = get(app, &path, &cookies).await;
        assert!(live.contains(&format!("b441 list live {marker}")), "{live}");
        switch(app, &cookies, Some(s)).await;
        let (_, staged) = get(app, &path, &cookies).await;
        assert!(
            staged.contains(&format!("b441 list staged {marker}")),
            "{staged}"
        );
    });
}

// =============================================================================
// Publish
// =============================================================================

/// Publishing S makes S's revision current on the same item id; what
/// belongs to that id (its alias, menu link, comment, file reference and
/// translation) still does; no second item row exists; the publish record's
/// before and after revisions are both of that item.
#[test]
fn publishing_makes_the_stage_revision_current_on_the_same_item() {
    run_test(async {
        let app = shared_app().await;
        common::ensure_translation_table(app);
        let s = stage(app, "b441p").await;
        let (user, _) = admin(app, "b441p").await;
        let marker = unique();
        let item = page(app, LIVE_STAGE_ID, user, &format!("b441 pub live {marker}")).await;
        let now = chrono::Utc::now().timestamp();
        let path = format!("/item/{}", item.id);

        let alias = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO url_alias (id, source, alias, language, stage_id, created) \
             VALUES ($1, $2, $3, 'en', $4, $5)",
        )
        .bind(alias)
        .bind(&path)
        .bind(format!("/b441-pub-{marker}"))
        .bind(LIVE_STAGE_ID)
        .bind(now)
        .execute(&app.db)
        .await
        .unwrap();
        let link = Uuid::now_v7();
        common::menu_links::put(
            &app.db,
            &[common::menu_links::Link {
                id: link,
                stage_id: LIVE_STAGE_ID,
                created: now,
                changed: now,
                ..common::menu_links::Link::new(
                    trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
                    "main",
                    &path,
                    "B441 link",
                )
            }],
        )
        .await;
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM url_alias WHERE id = $1")
                .bind(alias)
                .execute(&pool)
                .await;
            sqlx::query("DELETE FROM item WHERE kind = 7 AND id = $1")
                .bind(link)
                .execute(&pool)
                .await
                .expect("remove the links");
        });
        let comment = Uuid::now_v7();
        common::comments::Seed {
            id: comment,
            format: "filtered_html",
            created: now,
            ..common::comments::Seed::new(item.id, user, "b441 comment")
        }
        .store(&app.db)
        .await;
        let file = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, \
             created, changed) VALUES ($1, $2, 'b441.txt', $3, 'text/plain', 1, 1, $4, $4)",
        )
        .bind(file)
        .bind(user)
        .bind(format!("local://b441/{marker}.txt"))
        .bind(now)
        .execute(&app.db)
        .await
        .unwrap();
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query(
                "DELETE FROM item WHERE id = (SELECT media_id FROM file_managed WHERE id = $1)",
            )
            .bind(file)
            .execute(&pool)
            .await;
            let _ = sqlx::query("DELETE FROM file_managed WHERE id = $1")
                .bind(file)
                .execute(&pool)
                .await;
        });
        // The item's body references the file, as an uploaded image does, so
        // every save (and the publish) keeps the reference.
        let fields = serde_json::json!({
            "field_body": {"value": format!("<img src=\"/files/b441/{marker}.txt\">")}
        });
        sqlx::query("UPDATE item SET fields = $1 WHERE id = $2")
            .bind(&fields)
            .bind(item.id)
            .execute(&app.db)
            .await
            .unwrap();
        let mut conn = app.db.acquire().await.unwrap();
        trovato_kernel::content::media::adopt_files(
            &mut conn,
            trovato_kernel::content::item_write::ItemRow {
                id: item.id,
                item_type: &item.item_type,
                fields: &fields,
                menu: None,
            },
            &[file],
            &trovato_kernel::file::address::Named::default(),
            None,
            None,
        )
        .await
        .expect("give the file its media item");
        drop(conn);
        common::translate(
            &app.db,
            item.id,
            "it",
            "b441 translated",
            serde_json::json!({}),
        )
        .await;

        let staged_title = format!("b441 pub staged {marker}");
        app.state
            .items()
            .update_in_stage(item.id, retitle(&staged_title), s, &editor(user))
            .await
            .unwrap();
        let (pending, base) = pointer(&app.db, s, item.id).await.unwrap();

        let resolution = resolution_from(&[], false);
        let review = app
            .stage()
            .review(s, &editor(user), &resolution)
            .await
            .expect("review");
        let reviewed = review
            .items
            .iter()
            .find(|i| i.id == item.id)
            .unwrap_or_else(|| panic!("the review lists the item: {review:?}"));
        assert_eq!(
            reviewed.change,
            trovato_kernel::stage::review::ItemChange::Changed
        );
        assert_eq!(
            reviewed.live_revision_id, base,
            "it replaces Live's revision"
        );
        let outcome = app
            .stage()
            .publish_reviewed(s, &editor(user), &resolution, &review.fingerprint)
            .await
            .expect("publish");
        assert!(outcome.result.success, "{:?}", outcome.result);

        let after = live_row(&app.db, item.id).await;
        assert_eq!(
            after.current_revision_id,
            Some(pending),
            "S's revision is current"
        );
        assert_eq!(after.title, staged_title);
        assert_eq!(after.stage_id, LIVE_STAGE_ID);
        assert_eq!(
            pointer(&app.db, s, item.id).await,
            None,
            "the pointer is gone"
        );
        let rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE id = $1 OR item_group_id = $1")
                .bind(item.id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(rows, 1, "one item row");
        let alias_source: (String, Uuid) =
            sqlx::query_as("SELECT source, stage_id FROM url_alias WHERE id = $1")
                .bind(alias)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(alias_source, (path.clone(), LIVE_STAGE_ID));
        let link_path: String = sqlx::query_scalar(common::menu_links::sql(
            "SELECT path FROM {links} l WHERE id = $1",
        ))
        .bind(link)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(link_path, path);
        let comment_item: Uuid = sqlx::query_scalar("SELECT item_id FROM comment WHERE id = $1")
            .bind(comment)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(comment_item, item.id);
        let referenced: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM item_reference r JOIN file_managed f ON f.media_id = r.target_id \
             WHERE f.id = $1 AND r.source_id = $2",
        )
        .bind(file)
        .bind(item.id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(referenced, 1, "the file reference is the item's");
        let translated: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM item_translation WHERE item_id = $1 AND language = 'it'",
        )
        .bind(item.id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(translated, 1, "the translation is the item's");

        let record = outcome
            .items
            .iter()
            .find(|p| p.item_id == item.id)
            .expect("the publish record lists the item");
        assert_eq!(record.live_revision_before, base);
        assert_eq!(record.live_revision_after, Some(pending));
        for r in [base.unwrap(), pending] {
            assert_eq!(
                revision(&app.db, r).await.map(|r| r.0),
                Some(item.id),
                "both revisions are of the item"
            );
        }
    });
}

/// Skip leaves Live on its current revision and S's revision staged;
/// Cancel writes nothing.
#[test]
fn skip_keeps_the_stage_revision_and_cancel_writes_nothing() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441k").await;
        let (user, _) = admin(app, "b441k").await;
        let item = page(app, LIVE_STAGE_ID, user, "b441 skip live").await;
        let items = app.state.items();
        items
            .update_in_stage(item.id, retitle("b441 skip staged"), s, &editor(user))
            .await
            .unwrap();
        items
            .update(item.id, retitle("b441 skip live edit"), &editor(user))
            .await
            .unwrap();
        let pending = pointer(&app.db, s, item.id).await.unwrap();
        let live = live_row(&app.db, item.id).await;

        let cancelled = app
            .stage()
            .publish_with_resolution(s, ConflictResolution::Cancel)
            .await
            .unwrap();
        assert!(
            !cancelled.success,
            "Cancel with a conflict publishes nothing"
        );
        assert_eq!(
            live_row(&app.db, item.id).await,
            live,
            "Cancel writes nothing"
        );
        assert_eq!(pointer(&app.db, s, item.id).await, Some(pending));

        let skipped = app
            .stage()
            .publish_with_resolution(s, ConflictResolution::SkipAll)
            .await
            .unwrap();
        assert!(skipped.success, "{skipped:?}");
        assert_eq!(
            live_row(&app.db, item.id).await,
            live,
            "Skip leaves Live on its current revision"
        );
        assert_eq!(
            pointer(&app.db, s, item.id).await,
            Some(pending),
            "and S's revision staged"
        );
    });
}

// =============================================================================
// Conflicts
// =============================================================================

/// Live saved after S started from it is a `live_modified` conflict, decided
/// by revision ids: moving `changed` alone is none, and a new current
/// revision is one even with `changed` set back before S's edit.
#[test]
fn live_modified_is_decided_by_revision_ids_not_timestamps() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441m").await;
        let (user, _) = admin(app, "b441m").await;
        let item = page(app, LIVE_STAGE_ID, user, "b441 lm").await;
        app.state
            .items()
            .update_in_stage(item.id, retitle("b441 lm staged"), s, &editor(user))
            .await
            .unwrap();
        let key = item.id.to_string();
        let live_modified = |conflicts: &[trovato_kernel::stage::ConflictInfo]| {
            conflicts.iter().any(|c| {
                c.entity_type == "item"
                    && c.entity_id == key
                    && matches!(c.conflict_type, ConflictType::LiveModified { .. })
            })
        };

        sqlx::query("UPDATE item SET changed = changed + 86400 WHERE id = $1")
            .bind(item.id)
            .execute(&app.db)
            .await
            .unwrap();
        let conflicts = app.stage().detect_conflicts(s).await.unwrap();
        assert!(
            !live_modified(&conflicts),
            "a later timestamp on the same revision is no conflict: {conflicts:?}"
        );

        app.state
            .items()
            .update(item.id, retitle("b441 lm live edit"), &editor(user))
            .await
            .unwrap();
        sqlx::query("UPDATE item SET changed = 1 WHERE id = $1")
            .bind(item.id)
            .execute(&app.db)
            .await
            .unwrap();
        let conflicts = app.stage().detect_conflicts(s).await.unwrap();
        assert!(
            live_modified(&conflicts),
            "a new current revision is a conflict whatever the time: {conflicts:?}"
        );
    });
}

/// Two stages with revisions of one item is `cross_stage`, named by the
/// item's own id.
#[test]
fn two_stages_with_revisions_of_one_item_are_cross_stage() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441x").await;
        let t = stage(app, "b441xt").await;
        let (user, _) = admin(app, "b441x").await;
        let item = page(app, LIVE_STAGE_ID, user, "b441 cross").await;
        let items = app.state.items();
        items
            .update_in_stage(item.id, retitle("b441 cross s"), s, &editor(user))
            .await
            .unwrap();
        items
            .update_in_stage(item.id, retitle("b441 cross t"), t, &editor(user))
            .await
            .unwrap();
        let conflicts = app.stage().detect_conflicts(s).await.unwrap();
        let conflict = conflicts
            .iter()
            .find(|c| c.entity_type == "item" && c.entity_id == item.id.to_string())
            .unwrap_or_else(|| panic!("no conflict on the item: {conflicts:?}"));
        assert_eq!(
            conflict.conflict_type,
            ConflictType::CrossStage {
                other_stages: vec![t]
            }
        );
    });
}

// =============================================================================
// Discard
// =============================================================================

/// Discarding S's change to the item removes S's pending revision and leaves
/// Live as it was.
#[test]
fn discarding_the_stage_revision_removes_it_and_leaves_live() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441d").await;
        let (user, _) = admin(app, "b441d").await;
        let item = page(app, LIVE_STAGE_ID, user, "b441 discard").await;
        app.state
            .items()
            .update_in_stage(item.id, retitle("b441 discard staged"), s, &editor(user))
            .await
            .unwrap();
        let (pending, _) = pointer(&app.db, s, item.id).await.unwrap();
        let live = live_row(&app.db, item.id).await;

        app.stage()
            .discard(s, &editor(user), &format!("revision:{}", item.id))
            .await
            .expect("discard");
        assert_eq!(pointer(&app.db, s, item.id).await, None);
        assert_eq!(
            revision(&app.db, pending).await,
            None,
            "the revision is gone"
        );
        assert_eq!(live_row(&app.db, item.id).await, live, "Live is unchanged");
    });
}

/// A stage holding a pending revision is not deleted: its pointer would go
/// with it, and the edit with no word.
#[test]
fn a_stage_with_a_pending_revision_is_not_deleted() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441x").await;
        let (user, _) = admin(app, "b441x").await;
        let item = page(app, LIVE_STAGE_ID, user, "b441 keep stage").await;
        app.state
            .items()
            .update_in_stage(item.id, retitle("b441 keep stage staged"), s, &editor(user))
            .await
            .unwrap();

        let err = app
            .stage()
            .delete_stage(s)
            .await
            .expect_err("a stage with an unpublished edit is refused");
        assert!(
            format!("{err:#}").contains("1 item revision"),
            "the refusal names the revision: {err:#}"
        );
        // The database holds it too, whatever checked first.
        let deleted = sqlx::query("DELETE FROM category_tag WHERE id = $1")
            .bind(s)
            .execute(&app.db)
            .await;
        assert!(
            deleted.is_err(),
            "the stage row cannot go under its pointer"
        );
        assert!(pointer(&app.db, s, item.id).await.is_some());
    });
}

// =============================================================================
// New items in a stage
// =============================================================================

/// A brand new item created in S is still an item on S, and publishes as
/// before: its row moves to Live.
#[test]
fn a_new_item_in_a_stage_is_on_the_stage_and_publishes_as_before() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441n").await;
        let (user, _) = admin(app, "b441n").await;
        let item = page(app, s, user, "b441 new").await;
        app.state
            .items()
            .update_in_stage(item.id, retitle("b441 new edited"), s, &editor(user))
            .await
            .unwrap();
        assert_eq!(
            pointer(&app.db, s, item.id).await,
            None,
            "an item of S saves as before"
        );
        let row = live_row(&app.db, item.id).await;
        assert_eq!((row.title.as_str(), row.stage_id), ("b441 new edited", s));
        let result = app
            .stage()
            .publish_with_resolution(s, ConflictResolution::OverwriteAll)
            .await
            .unwrap();
        assert!(result.success, "{result:?}");
        assert_eq!(live_row(&app.db, item.id).await.stage_id, LIVE_STAGE_ID);
    });
}

// =============================================================================
// Retiring copies
// =============================================================================

/// The copy migration turns a seeded copy (a second row of the group on S,
/// with a staged alias to `/item/{copy}`) into a revision of the Live
/// original pending in S, repoints the alias to `/item/{original}`, and
/// removes the copy row.
#[test]
fn the_copy_migration_turns_a_copy_into_a_pending_revision() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441c").await;
        let (user, _) = admin(app, "b441c").await;
        let marker = unique();
        let original = page(app, LIVE_STAGE_ID, user, &format!("b441 orig {marker}")).await;
        let copy = Uuid::now_v7();
        let copy_revision = Uuid::now_v7();
        let now = chrono::Utc::now().timestamp();
        sqlx::query(
            "INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, \
             changed, promote, sticky, fields, stage_id, item_group_id) \
             VALUES ($1, NULL, 'page', $2, $3, 1, $4, $4, 0, 0, '{\"b441\": \"copy\"}', $5, $6)",
        )
        .bind(copy)
        .bind(format!("b441 copy {marker}"))
        .bind(user)
        .bind(now + 5)
        .bind(s)
        .bind(original.id)
        .execute(&app.db)
        .await
        .unwrap();
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(copy)
                .execute(&pool)
                .await;
        });
        sqlx::query(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created) \
             VALUES ($1, $2, $3, $4, 1, '{\"b441\": \"copy\"}', $5)",
        )
        .bind(copy_revision)
        .bind(copy)
        .bind(user)
        .bind(format!("b441 copy {marker}"))
        .bind(now + 5)
        .execute(&app.db)
        .await
        .unwrap();
        sqlx::query("UPDATE item SET current_revision_id = $1 WHERE id = $2")
            .bind(copy_revision)
            .bind(copy)
            .execute(&app.db)
            .await
            .unwrap();
        let alias = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO url_alias (id, source, alias, language, stage_id, created) \
             VALUES ($1, $2, $3, 'en', $4, $5)",
        )
        .bind(alias)
        .bind(
            format!("/item/{}", copy.simple())
                .to_uppercase()
                .replace("/ITEM/", "/item/"),
        )
        .bind(format!("/b441-copy-{marker}"))
        .bind(s)
        .bind(now)
        .execute(&app.db)
        .await
        .unwrap();
        let live = live_row(&app.db, original.id).await;

        let report: serde_json::Value = sqlx::query_scalar("SELECT stage_retire_item_copies($1)")
            .bind(s)
            .fetch_one(&app.db)
            .await
            .expect("the conversion runs");
        assert_eq!(report["copies"], 1, "{report}");

        let (pending, base) = pointer(&app.db, s, original.id)
            .await
            .expect("S has a pending revision of the original");
        assert_eq!(base, original.current_revision_id);
        let (of, made_in, title) = revision(&app.db, pending).await.unwrap();
        assert_eq!(
            (of, made_in, title),
            (original.id, Some(s), format!("b441 copy {marker}"))
        );
        let fields: serde_json::Value =
            sqlx::query_scalar("SELECT fields FROM item_revision WHERE id = $1")
                .bind(pending)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(fields, serde_json::json!({ "b441": "copy" }));
        let source: String = sqlx::query_scalar("SELECT source FROM url_alias WHERE id = $1")
            .bind(alias)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(source, format!("/item/{}", original.id));
        let gone: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE id = $1")
            .bind(copy)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(gone, 0, "the copy row is removed");
        assert_eq!(
            live_row(&app.db, original.id).await,
            live,
            "Live is unchanged"
        );
    });
}

/// An old style copy of `original` on `stage`, made at `at`, with one revision.
async fn insert_copy(
    app: &TestApp,
    stage: Uuid,
    original: Uuid,
    author: Uuid,
    title: &str,
    at: i64,
) -> Uuid {
    let copy = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, current_revision_id, type, title, author_id, status, created, \
         changed, promote, sticky, fields, stage_id, item_group_id) \
         VALUES ($1, NULL, 'page', $2, $3, 1, $4, $4, 0, 0, '{}', $5, $6)",
    )
    .bind(copy)
    .bind(title)
    .bind(author)
    .bind(at)
    .bind(stage)
    .bind(original)
    .execute(&app.db)
    .await
    .unwrap();
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(copy)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM stage_retired_copy_translation WHERE copy_id = $1")
            .bind(copy)
            .execute(&pool)
            .await;
    });
    let revision = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created) \
         VALUES ($1, $2, $3, $4, 1, '{}', $5)",
    )
    .bind(revision)
    .bind(copy)
    .bind(author)
    .bind(title)
    .bind(at)
    .execute(&app.db)
    .await
    .unwrap();
    sqlx::query("UPDATE item SET current_revision_id = $1 WHERE id = $2")
        .bind(revision)
        .bind(copy)
        .execute(&app.db)
        .await
        .unwrap();
    copy
}

/// The copy migration bases each pending revision on what Live showed when
/// the copy was made: a copy made in the same second as Live's current
/// revision, and one made after a Live draft that never went live, are both
/// based on the current revision, so neither is reported live modified. A
/// copy's translations are kept aside, not dropped.
#[test]
fn the_copy_migration_bases_on_what_live_showed_and_keeps_translations() {
    run_test(async {
        let app = shared_app().await;
        common::ensure_translation_table(app);
        let s = stage(app, "b441cb").await;
        let t = stage(app, "b441ct").await;
        let (user, _) = admin(app, "b441cb").await;
        let marker = unique();
        let original = page(app, LIVE_STAGE_ID, user, &format!("b441 base {marker}")).await;
        let current = original.current_revision_id.expect("a current revision");
        let t0: i64 = sqlx::query_scalar("SELECT created FROM item_revision WHERE id = $1")
            .bind(current)
            .fetch_one(&app.db)
            .await
            .unwrap();
        // A draft on Live after the current revision, never made current.
        sqlx::query(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, \
             moderation_state) VALUES ($1, $2, $3, 'b441 live draft', 0, '{}', $4, 'draft')",
        )
        .bind(Uuid::now_v7())
        .bind(original.id)
        .bind(user)
        .bind(t0 + 1)
        .execute(&app.db)
        .await
        .unwrap();
        let same_second = insert_copy(app, s, original.id, user, "b441 same second", t0).await;
        let after_draft = insert_copy(app, t, original.id, user, "b441 after draft", t0 + 2).await;
        common::translate(
            &app.db,
            same_second,
            "it",
            "b441 copy translated",
            serde_json::json!({"x": 1}),
        )
        .await;

        for stage in [s, t] {
            let report: serde_json::Value =
                sqlx::query_scalar("SELECT stage_retire_item_copies($1)")
                    .bind(stage)
                    .fetch_one(&app.db)
                    .await
                    .expect("the conversion runs");
            assert_eq!(report["copies"], 1, "{report}");
        }
        for stage in [s, t] {
            let (_, base) = pointer(&app.db, stage, original.id).await.unwrap();
            assert_eq!(base, Some(current), "based on what Live showed");
        }
        let review = app
            .stage()
            .review(s, &editor(user), &resolution_from(&[], false))
            .await
            .unwrap();
        assert!(
            !review
                .conflicts
                .iter()
                .any(|c| c.code == trovato_kernel::stage::review::ConflictCode::LiveModified),
            "{:#?}",
            review.conflicts
        );
        let kept: (Uuid, Uuid, String, String) = sqlx::query_as(
            "SELECT original_id, stage_id, language, title FROM stage_retired_copy_translation \
             WHERE copy_id = $1",
        )
        .bind(same_second)
        .fetch_one(&app.db)
        .await
        .expect("the copy's translation is kept aside");
        assert_eq!(
            kept,
            (
                original.id,
                s,
                "it".to_string(),
                "b441 copy translated".to_string()
            )
        );
        // With every version the copy's translation had, and as readers saw it.
        let (status, titles): (i16, serde_json::Value) = sqlx::query_as(
            "SELECT status, jsonb_path_query_array(versions, '$[*].title') \
             FROM stage_retired_copy_translation WHERE copy_id = $1",
        )
        .bind(same_second)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(status, 1);
        assert_eq!(titles, serde_json::json!(["b441 copy translated"]));
        let _ = after_draft;
    });
}

// =============================================================================
// The save paths, through their forms
// =============================================================================

async fn post_form(app: &TestApp, path: &str, cookies: &str, body: String) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::post(path)
                .header("content-type", "application/x-www-form-urlencoded")
                .header("x-forwarded-for", common::test_ip_for(cookies))
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    body_of(response).await
}

/// `_token` and `_form_build_id` of the one form on `html`.
fn form_tokens(html: &str) -> String {
    let value = |name: &str| {
        let at = html
            .find(&format!("name=\"{name}\""))
            .unwrap_or_else(|| panic!("no {name} on the form"));
        let rest = &html[at..];
        let start = rest.find("value=\"").expect("a value") + 7;
        let end = rest[start..].find('"').expect("a closing quote");
        rest[start..start + end].to_string()
    };
    format!(
        "_token={}&_form_build_id={}",
        urlencoding::encode(&value("_token")),
        urlencoding::encode(&value("_form_build_id"))
    )
}

/// A Live alias of `item` and one on stage `t`, removed at the end.
async fn aliases_of(app: &TestApp, item: Uuid, t: Uuid, marker: &str) -> (Uuid, Uuid) {
    let mut ids = Vec::new();
    for (stage, path) in [
        (LIVE_STAGE_ID, format!("/b441-live-{marker}")),
        (t, format!("/b441-other-{marker}")),
    ] {
        let id = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO url_alias (id, source, alias, language, stage_id, created) \
             VALUES ($1, $2, $3, 'en', $4, 0)",
        )
        .bind(id)
        .bind(format!("/item/{item}"))
        .bind(path)
        .bind(stage)
        .execute(&app.db)
        .await
        .unwrap();
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM url_alias WHERE id = $1")
                .bind(id)
                .execute(&pool)
                .await;
        });
        ids.push(id);
    }
    (ids[0], ids[1])
}

async fn alias_exists(app: &TestApp, id: Uuid) -> bool {
    sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM url_alias WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
        == 1
}

/// The item edit form, submitted in S as a browser does (its stage select
/// still naming the item's own stage, Live, and the alias field emptied),
/// saves S's revision: Live's row, Live's address and another stage's alias
/// are untouched.
#[test]
fn the_item_edit_form_in_a_stage_saves_a_stage_revision_and_keeps_every_alias() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441fe").await;
        let t = stage(app, "b441ft").await;
        let (user, cookies) = admin(app, "b441fe").await;
        let marker = unique();
        let item = page(
            app,
            LIVE_STAGE_ID,
            user,
            &format!("b441 form live {marker}"),
        )
        .await;
        let (live_alias, other_alias) = aliases_of(app, item.id, t, &marker).await;
        let live = live_row(&app.db, item.id).await;

        switch(app, &cookies, Some(s)).await;
        let (status, html) = get(app, &format!("/item/{}/edit", item.id), &cookies).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        let staged_title = format!("b441 form staged {marker}");
        let (status, body) = post_form(
            app,
            &format!("/item/{}/edit", item.id),
            &cookies,
            format!(
                "{}&title={}&_stage={LIVE_STAGE_ID}&url_alias=",
                form_tokens(&html),
                urlencoding::encode(&staged_title)
            ),
        )
        .await;
        switch(app, &cookies, None).await;
        assert!(status.is_redirection(), "the save lands: {status} {body}");

        assert_eq!(live_row(&app.db, item.id).await, live, "Live is unchanged");
        let (pending, base) = pointer(&app.db, s, item.id)
            .await
            .expect("S has a pending revision");
        assert_eq!(base, item.current_revision_id);
        assert_eq!(revision(&app.db, pending).await.unwrap().2, staged_title);
        assert!(alias_exists(app, live_alias).await, "Live's address stays");
        assert!(alias_exists(app, other_alias).await, "T's alias stays");
    });
}

/// The admin content edit form in S saves S's revision too, never Live.
#[test]
fn the_admin_content_edit_form_in_a_stage_saves_a_stage_revision() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441ae").await;
        let t = stage(app, "b441at").await;
        let (user, cookies) = admin(app, "b441ae").await;
        let marker = unique();
        let item = page(
            app,
            LIVE_STAGE_ID,
            user,
            &format!("b441 admin live {marker}"),
        )
        .await;
        let (live_alias, other_alias) = aliases_of(app, item.id, t, &marker).await;
        let live = live_row(&app.db, item.id).await;

        switch(app, &cookies, Some(s)).await;
        let path = format!("/admin/content/{}/edit", item.id);
        let (status, html) = get(app, &path, &cookies).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        let staged_title = format!("b441 admin staged {marker}");
        let (status, body) = post_form(
            app,
            &path,
            &cookies,
            format!(
                "{}&title={}&_stage={LIVE_STAGE_ID}&url_alias=",
                form_tokens(&html),
                urlencoding::encode(&staged_title)
            ),
        )
        .await;
        // The form shows the stage's version once saved.
        let (_, again) = get(app, &path, &cookies).await;
        switch(app, &cookies, None).await;
        assert!(status.is_redirection(), "the save lands: {status} {body}");

        assert_eq!(live_row(&app.db, item.id).await, live, "Live is unchanged");
        let (pending, _) = pointer(&app.db, s, item.id)
            .await
            .expect("S has a pending revision");
        assert_eq!(revision(&app.db, pending).await.unwrap().2, staged_title);
        assert!(
            again.contains(&staged_title),
            "the form in S shows S's version"
        );
        assert!(alias_exists(app, live_alias).await, "Live's address stays");
        assert!(alias_exists(app, other_alias).await, "T's alias stays");
    });
}

/// A save naming the stage the item is already on is no move, and in S it
/// is S's revision, not a Live write.
#[test]
fn naming_the_items_own_stage_in_a_stage_save_is_still_a_stage_revision() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441ns").await;
        let (user, _) = admin(app, "b441ns").await;
        let item = page(app, LIVE_STAGE_ID, user, "b441 own stage live").await;
        let live = live_row(&app.db, item.id).await;
        let mut input = retitle("b441 own stage staged");
        input.stage_id = Some(LIVE_STAGE_ID);
        app.state
            .items()
            .update_in_stage(item.id, input, s, &editor(user))
            .await
            .unwrap();
        assert_eq!(live_row(&app.db, item.id).await, live, "Live is unchanged");
        assert!(pointer(&app.db, s, item.id).await.is_some());
    });
}

// =============================================================================
// Live history and moderation
// =============================================================================

const MODERATED: &str = "b441_moderated";

async fn moderated_type(app: &TestApp) {
    let settings = serde_json::json!({ "fields": [], "moderation": true });
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, $1, '', true, 'Title', 'b441_test', $2) ON CONFLICT (type) DO NOTHING",
    )
    .bind(MODERATED)
    .bind(&settings)
    .execute(&app.db)
    .await
    .unwrap();
    app.state
        .content_types()
        .replace(MODERATED, MODERATED, None, settings)
        .await
        .ok();
}

/// A published item of the moderated type, with `fields`.
async fn moderated_item(
    app: &TestApp,
    author: Uuid,
    title: &str,
    fields: serde_json::Value,
) -> Item {
    moderated_type(app).await;
    let item = app
        .state
        .items()
        .create_moderated(
            CreateItem {
                item_type: MODERATED.to_string(),
                title: title.to_string(),
                author_id: author,
                status: None,
                promote: None,
                sticky: None,
                fields: Some(fields),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            },
            None,
            Some("published"),
            &editor(author),
        )
        .await
        .expect("create item");
    let pool = app.db.clone();
    let id = item.id;
    defer_cleanup(move || async move {
        let _ = Item::delete(&pool, id).await;
    });
    item
}

fn edit(title: Option<&str>, fields: Option<serde_json::Value>) -> UpdateItem {
    UpdateItem {
        title: title.map(str::to_string),
        fields,
        ..retitle("")
    }
}

/// Live history leaves a stage's unpublished revision out (the list and a
/// lookup by its id), and takes it in once a publish made it current.
#[test]
fn live_history_leaves_out_a_pending_revision_until_it_is_published() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441hi").await;
        let (user, _) = admin(app, "b441hi").await;
        let item = page(app, LIVE_STAGE_ID, user, "b441 history live").await;
        app.state
            .items()
            .update_in_stage(item.id, retitle("b441 history staged"), s, &editor(user))
            .await
            .unwrap();
        let (pending, _) = pointer(&app.db, s, item.id).await.unwrap();

        let listed = |revisions: Vec<trovato_kernel::models::ItemRevision>| {
            revisions.iter().any(|r| r.id == pending)
        };
        assert!(!listed(
            Item::get_revisions(&app.db, item.id).await.unwrap()
        ));
        assert!(
            Item::get_revision(&app.db, pending)
                .await
                .unwrap()
                .is_none()
        );

        let result = app
            .stage()
            .publish_with_resolution(s, ConflictResolution::OverwriteAll)
            .await
            .unwrap();
        assert!(result.success, "{result:?}");
        assert!(listed(Item::get_revisions(&app.db, item.id).await.unwrap()));
        assert!(
            Item::get_revision(&app.db, pending)
                .await
                .unwrap()
                .is_some()
        );
    });
}

/// After a stage revision is published over a newer Live edit, it is the
/// item's latest revision, and the next moderated save on Live keeps its
/// content: the older Live edit is never taken for a draft ahead of it.
#[test]
fn a_published_stage_revision_is_the_latest_and_a_later_save_keeps_it() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441ml").await;
        let (user, _) = admin(app, "b441ml").await;
        let item =
            moderated_item(app, user, "b441 mod live", serde_json::json!({"x": "live"})).await;
        let staged = serde_json::json!({"x": "stage"});
        app.state
            .items()
            .update_in_stage(
                item.id,
                edit(Some("b441 mod staged"), Some(staged.clone())),
                s,
                &editor(user),
            )
            .await
            .unwrap();
        let (pending, _) = pointer(&app.db, s, item.id).await.unwrap();
        // A Live edit after the stage's, published on Live.
        app.state
            .items()
            .update_moderated(
                item.id,
                edit(
                    Some("b441 mod live edit"),
                    Some(serde_json::json!({"x": "live edit"})),
                ),
                Some("published"),
                &editor(user),
            )
            .await
            .unwrap();
        // Another Live revision made before the publish, in the second the
        // publish lands in: its id is taken now, its time once that second
        // is known. Times are in seconds, so only the order within the
        // second tells it from the published revision.
        let same_second = Uuid::now_v7();
        let result = app
            .stage()
            .publish_with_resolution(s, ConflictResolution::OverwriteAll)
            .await
            .unwrap();
        assert!(result.success, "{result:?}");
        sqlx::query(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created) \
             SELECT $1, $2, $3, 'b441 mod same second', 1, '{}', published_at \
             FROM stage_published_revision WHERE revision_id = $4",
        )
        .bind(same_second)
        .bind(item.id)
        .bind(user)
        .bind(pending)
        .execute(&app.db)
        .await
        .unwrap();

        let latest = Item::latest_revision(&app.db, item.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            latest.id, pending,
            "the published revision is the latest, ahead of a Live revision \
             made just before the publish in the same second"
        );
        app.state
            .items()
            .update_moderated(
                item.id,
                edit(Some("b441 mod after"), None),
                Some("published"),
                &editor(user),
            )
            .await
            .unwrap();
        let fields: serde_json::Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(item.id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(
            fields, staged,
            "the published content survives a title only save"
        );
    });
}

/// A moderated save in a stage continues the stage's own revision: a draft
/// saved on Live is never taken into it.
#[test]
fn a_moderated_stage_save_continues_the_stage_revision_not_a_live_draft() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441md").await;
        let (user, _) = admin(app, "b441md").await;
        let item =
            moderated_item(app, user, "b441 md live", serde_json::json!({"x": "live"})).await;
        // A draft ahead of the published revision, on Live.
        app.state
            .items()
            .update_moderated(
                item.id,
                edit(
                    Some("b441 md live draft"),
                    Some(serde_json::json!({"x": "live draft"})),
                ),
                Some("draft"),
                &editor(user),
            )
            .await
            .unwrap();
        let first = serde_json::json!({"x": "stage one"});
        app.state
            .items()
            .update_in_stage(
                item.id,
                edit(Some("b441 md stage one"), Some(first.clone())),
                s,
                &editor(user),
            )
            .await
            .unwrap();
        app.state
            .items()
            .update_in_stage(
                item.id,
                edit(Some("b441 md stage two"), None),
                s,
                &editor(user),
            )
            .await
            .unwrap();
        let (pending, _) = pointer(&app.db, s, item.id).await.unwrap();
        let fields: serde_json::Value =
            sqlx::query_scalar("SELECT fields FROM item_revision WHERE id = $1")
                .bind(pending)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(fields, first, "the stage's fields, not the Live draft's");
    });
}

// =============================================================================
// Concurrency
// =============================================================================

/// The base a stage's first edit records is the current revision the edit
/// was built from, as the caller read it: a Live save landing after that
/// read is a `live_modified` conflict, not taken for the base.
#[test]
fn the_base_is_the_revision_the_edit_read() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441br").await;
        let (user, _) = admin(app, "b441br").await;
        let item = page(app, LIVE_STAGE_ID, user, "b441 base read").await;
        let read = item.current_revision_id;
        // Live moves on after the stage's edit read the item.
        app.state
            .items()
            .update(item.id, retitle("b441 base live moved"), &editor(user))
            .await
            .unwrap();
        Item::insert_stage_revision(
            &app.db,
            item.id,
            s,
            user,
            "b441 base staged",
            1,
            &serde_json::json!({}),
            None,
            None,
            read,
        )
        .await
        .unwrap();
        assert_eq!(pointer(&app.db, s, item.id).await.unwrap().1, read);
        let conflicts = app.stage().detect_conflicts(s).await.unwrap();
        assert!(
            conflicts.iter().any(|c| c.entity_id == item.id.to_string()
                && matches!(c.conflict_type, ConflictType::LiveModified { .. })),
            "{conflicts:?}"
        );
    });
}

/// A writer that locks an item and then its pointer (an import) and a
/// publish of that pointer take the two rows in the same order, item first:
/// while the writer holds the item, the publish waits for it without holding
/// the pointer, so the writer gets the pointer and both finish.
#[test]
fn a_publish_takes_the_item_before_the_pointer() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441lk").await;
        let (user, _) = admin(app, "b441lk").await;
        let item = page(app, LIVE_STAGE_ID, user, "b441 lock order").await;
        app.state
            .items()
            .update_in_stage(item.id, retitle("b441 lock order staged"), s, &editor(user))
            .await
            .unwrap();

        let mut writer = app.db.begin().await.unwrap();
        let writer_pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *writer)
            .await
            .unwrap();
        sqlx::query("SELECT id FROM item WHERE id = $1 FOR UPDATE")
            .bind(item.id)
            .fetch_one(&mut *writer)
            .await
            .unwrap();
        let publisher = app.stage().clone();
        let publish = tokio::spawn(async move {
            publisher
                .publish_with_resolution(s, ConflictResolution::OverwriteAll)
                .await
        });
        // Wait until this publish is blocked by this writer, on its item
        // lock: only this test's writer holds that item, so the backend it
        // blocks is this publish, and it is waiting before the pointer.
        let mut waiting = false;
        let mut watch = trovato_test_utils::login_role::activity_watcher(&app.db).await;
        for _ in 0..200 {
            let n: i64 = sqlx::query_scalar(
                "SELECT COUNT(*) FROM pg_stat_activity \
                 WHERE $1 = ANY(pg_blocking_pids(pid)) AND query LIKE '%FROM item%FOR SHARE%'",
            )
            .bind(writer_pid)
            .fetch_one(&mut watch)
            .await
            .unwrap();
            if n > 0 {
                waiting = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(waiting, "the publish waits for this writer's item lock");
        sqlx::query("SET LOCAL lock_timeout = '5s'")
            .execute(&mut *writer)
            .await
            .unwrap();
        let got = sqlx::query(
            "SELECT item_id FROM stage_item_revision WHERE stage_id = $1 AND item_id = $2 FOR UPDATE",
        )
        .bind(s)
        .bind(item.id)
        .fetch_optional(&mut *writer)
        .await;
        writer.rollback().await.unwrap();
        assert!(got.is_ok(), "the writer gets the pointer: {got:?}");
        let result = publish.await.unwrap().unwrap();
        assert!(result.success, "{result:?}");
    });
}

// =============================================================================
// Saves the stage cannot hold
// =============================================================================

/// A form opened in S and submitted after S was deleted fails: the save is
/// never written on Live in its place.
#[test]
fn a_save_in_a_stage_that_is_gone_is_refused_not_written_on_live() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441gone").await;
        let (user, cookies) = admin(app, "b441gone").await;
        let marker = unique();
        let item = page(
            app,
            LIVE_STAGE_ID,
            user,
            &format!("b441 gone live {marker}"),
        )
        .await;
        let live = live_row(&app.db, item.id).await;
        let revisions = revision_count(&app.db, item.id).await;

        switch(app, &cookies, Some(s)).await;
        let path = format!("/item/{}/edit", item.id);
        let (status, html) = get(app, &path, &cookies).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        app.stage()
            .delete_stage(s)
            .await
            .expect("an empty stage deletes");
        let (status, body) = post_form(
            app,
            &path,
            &cookies,
            format!(
                "{}&title={}",
                form_tokens(&html),
                urlencoding::encode(&format!("b441 gone saved {marker}"))
            ),
        )
        .await;
        let _ = switch_back(app, &cookies).await;
        assert_eq!(status, StatusCode::CONFLICT, "{body}");
        assert_eq!(live_row(&app.db, item.id).await, live, "Live is unchanged");
        assert_eq!(
            revision_count(&app.db, item.id).await,
            revisions,
            "no revision"
        );
    });
}

/// Back to Live, whatever the session's stage is now.
async fn switch_back(app: &TestApp, cookies: &str) -> StatusCode {
    let request = Request::post("/admin/stage/switch")
        .header("content-type", "application/json")
        .header("x-forwarded-for", common::test_ip_for(cookies))
        .header("x-csrf-token", csrf(app, cookies).await);
    app.request_with_cookies(
        request.body(Body::from(r#"{"stage_id":null}"#)).unwrap(),
        cookies,
    )
    .await
    .status()
}

/// A revision holds title, fields and status. An edit in a stage that would
/// change the item's sticky placement or author is refused before anything
/// is written, rather than saved without it; asking for the values already
/// stored is no change.
#[test]
fn a_stage_save_changing_what_a_revision_cannot_hold_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441lo").await;
        let (user, _) = admin(app, "b441lo").await;
        let (other, _) = admin(app, "b441lo2").await;
        let item = page(app, LIVE_STAGE_ID, user, "b441 live only").await;
        let live = live_row(&app.db, item.id).await;

        for input in [
            UpdateItem {
                sticky: Some(1 - item.sticky),
                ..retitle("b441 live only sticky")
            },
            UpdateItem {
                author_id: Some(other),
                ..retitle("b441 live only author")
            },
        ] {
            let err = app
                .state
                .items()
                .update_in_stage(item.id, input, s, &editor(user))
                .await
                .expect_err("refused");
            assert_eq!(
                err.downcast_ref::<trovato_kernel::content::WriteDenied>(),
                Some(&trovato_kernel::content::WriteDenied::LiveOnlyInStage),
                "{err:#}"
            );
        }
        assert!(
            pointer(&app.db, s, item.id).await.is_none(),
            "nothing staged"
        );
        assert_eq!(live_row(&app.db, item.id).await, live, "Live is unchanged");

        // The stored values, as a form posts them, are no change.
        let unchanged = UpdateItem {
            sticky: Some(item.sticky),
            promote: Some(item.promote),
            author_id: Some(item.author_id),
            created: Some(item.created - item.created.rem_euclid(60)),
            ..retitle("b441 live only same")
        };
        app.state
            .items()
            .update_in_stage(item.id, unchanged, s, &editor(user))
            .await
            .unwrap();
        assert!(pointer(&app.db, s, item.id).await.is_some());
    });
}

/// An item of stage T edited with the session in S saves on T, as an item
/// of a stage always has: S gets no pending revision, which no publish
/// could make current (a publish does so on Live items only).
#[test]
fn an_item_of_another_stage_is_never_given_a_pending_revision() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441os").await;
        let t = stage(app, "b441ot").await;
        let (user, _) = admin(app, "b441os").await;
        let item = page(app, t, user, "b441 on t").await;
        app.state
            .items()
            .update_in_stage(
                item.id,
                retitle("b441 on t edited from s"),
                s,
                &editor(user),
            )
            .await
            .unwrap();
        assert!(
            pointer(&app.db, s, item.id).await.is_none(),
            "no pointer in S"
        );
        let (stage_id, title): (Uuid, String) =
            sqlx::query_as("SELECT stage_id, title FROM item WHERE id = $1")
                .bind(item.id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!((stage_id, title.as_str()), (t, "b441 on t edited from s"));
    });
}

/// The stage pointer is written only for a revision of its own item made in
/// its own stage: a mismatched pair is refused, never shown as another
/// item's content.
#[test]
fn a_pointer_to_another_items_revision_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441pm").await;
        let (user, _) = admin(app, "b441pm").await;
        let a = page(app, LIVE_STAGE_ID, user, "b441 pointer a").await;
        let b = page(app, LIVE_STAGE_ID, user, "b441 pointer b").await;
        app.state
            .items()
            .update_in_stage(b.id, retitle("b441 pointer b staged"), s, &editor(user))
            .await
            .unwrap();
        let (b_revision, _) = pointer(&app.db, s, b.id).await.unwrap();
        let mut conn = app.db.acquire().await.unwrap();
        let refused = Item::point_stage_at(
            &mut conn,
            s,
            a.id,
            b_revision,
            a.current_revision_id,
            user,
            0,
        )
        .await;
        assert!(refused.is_err(), "another item's revision is refused");
        // Nor a Live revision of the item itself.
        let refused = Item::point_stage_at(
            &mut conn,
            s,
            a.id,
            a.current_revision_id.unwrap(),
            a.current_revision_id,
            user,
            0,
        )
        .await;
        assert!(
            refused.is_err(),
            "a revision not made in the stage is refused"
        );
        drop(conn);
        assert!(pointer(&app.db, s, a.id).await.is_none());
    });
}

// =============================================================================
// Reads and review
// =============================================================================

/// The admin content list in S decides access on the version it shows: a
/// viewer who may read the published Live row but not an unpublished staged
/// version of someone else's item does not see the staged title.
#[test]
fn the_admin_list_in_a_stage_decides_access_on_the_version_it_shows() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441al").await;
        let (author, _) = admin(app, "b441al").await;
        let (_, viewer) = common::user_holding(
            app,
            "b441alv",
            &["access content", "access content overview", "use stages"],
        )
        .await;
        let marker = unique();
        let item = page(
            app,
            LIVE_STAGE_ID,
            author,
            &format!("b441 al live {marker}"),
        )
        .await;
        let staged_title = format!("b441 al staged {marker}");
        app.state
            .items()
            .update_in_stage(
                item.id,
                UpdateItem {
                    status: Some(0),
                    ..retitle(&staged_title)
                },
                s,
                &editor(author),
            )
            .await
            .unwrap();

        let list = format!("/admin/content?q={marker}");
        let (status, on_live) = get(app, &list, &viewer).await;
        assert_eq!(status, StatusCode::OK, "{on_live}");
        assert!(
            on_live.contains(&format!("b441 al live {marker}")),
            "Live lists it"
        );
        switch(app, &viewer, Some(s)).await;
        let (status, in_stage) = get(app, &list, &viewer).await;
        switch(app, &viewer, None).await;
        assert_eq!(status, StatusCode::OK, "{in_stage}");
        assert!(
            !in_stage.contains(&staged_title),
            "the unpublished staged version is not shown to a viewer who may not read it"
        );
    });
}

/// Review names one edit: the author and the time of the revision the stage
/// holds now, not the first edit's time beside the latest edit's author.
#[test]
fn review_names_the_author_and_time_of_the_same_edit() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441rv").await;
        let (alice, _) = admin(app, "b441alice").await;
        let (bob, _) = admin(app, "b441bob").await;
        let item = page(app, LIVE_STAGE_ID, alice, "b441 review live").await;
        app.state
            .items()
            .update_in_stage(item.id, retitle("b441 review alice"), s, &editor(alice))
            .await
            .unwrap();
        // Alice's edit was yesterday.
        sqlx::query(
            "UPDATE stage_item_revision SET staged_at = staged_at - 86400 \
             WHERE stage_id = $1 AND item_id = $2",
        )
        .bind(s)
        .bind(item.id)
        .execute(&app.db)
        .await
        .unwrap();
        app.state
            .items()
            .update_in_stage(item.id, retitle("b441 review bob"), s, &editor(bob))
            .await
            .unwrap();
        let (pending, _) = pointer(&app.db, s, item.id).await.unwrap();
        let (bob_name, bob_at): (String, i64) = sqlx::query_as(
            "SELECT u.name, r.created FROM item_revision r JOIN users u ON u.id = r.author_id \
             WHERE r.id = $1",
        )
        .bind(pending)
        .fetch_one(&app.db)
        .await
        .unwrap();

        let review = app
            .stage()
            .review(s, &editor(alice), &resolution_from(&[], false))
            .await
            .unwrap();
        let reviewed = review.items.iter().find(|i| i.id == item.id).unwrap();
        assert_eq!(reviewed.staged_by.as_deref(), Some(bob_name.as_str()));
        assert_eq!(
            reviewed.staged_at,
            Some(bob_at),
            "Bob's time with Bob's name"
        );
    });
}

// =============================================================================
// Concurrent publishes
// =============================================================================

/// Two publishes that share a Live item (two stages with a pending revision
/// of it, or one stage published twice at once) never deadlock: one waits
/// for the other, and both finish.
#[test]
fn concurrent_publishes_of_one_item_do_not_deadlock() {
    run_test(async {
        let app = shared_app().await;
        let (user, _) = admin(app, "b441cp").await;
        for round in 0..4 {
            let s = stage(app, "b441cps").await;
            let t = stage(app, "b441cpt").await;
            let item = page(
                app,
                LIVE_STAGE_ID,
                user,
                &format!("b441 concurrent {round}"),
            )
            .await;
            for stage in [s, t] {
                app.state
                    .items()
                    .update_in_stage(
                        item.id,
                        retitle(&format!("b441 concurrent {stage}")),
                        stage,
                        &editor(user),
                    )
                    .await
                    .unwrap();
            }
            let publish = |stage: Uuid| {
                let publisher = app.stage().clone();
                tokio::spawn(async move {
                    publisher
                        .publish_with_resolution(stage, ConflictResolution::OverwriteAll)
                        .await
                })
            };
            // Two stages, and the first of them twice.
            let runs = [publish(s), publish(t), publish(s)];
            for run in runs {
                let outcome = run.await.unwrap();
                assert!(outcome.is_ok(), "round {round}: {outcome:?}");
            }
            assert!(pointer(&app.db, s, item.id).await.is_none());
            assert!(pointer(&app.db, t, item.id).await.is_none());
        }
    });
}

// =============================================================================
// Copies the conversion must not convert
// =============================================================================

/// Before the conversion, as the migrations run: a copy its own stage
/// deletes is removed, never made a pending revision; a copy of another
/// tenant's item leaves the group and stays on its stage.
#[test]
fn copies_the_conversion_must_not_convert_are_set_aside() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441sa").await;
        let (user, _) = admin(app, "b441sa").await;
        let now = chrono::Utc::now().timestamp();

        // A copy S deletes, with S's alias to it.
        let original = page(app, LIVE_STAGE_ID, user, "b441 set aside original").await;
        let deleted = insert_copy(app, s, original.id, user, "b441 set aside deleted", now).await;
        sqlx::query(
            "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) \
             VALUES ($1, 'item', $2, $3)",
        )
        .bind(s)
        .bind(deleted.to_string())
        .bind(now)
        .execute(&app.db)
        .await
        .unwrap();
        let alias = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO url_alias (id, source, alias, language, stage_id, created) \
             VALUES ($1, $2, $3, 'en', $4, 0)",
        )
        .bind(alias)
        .bind(format!("/item/{deleted}"))
        .bind(format!("/b441-set-aside-{}", unique()))
        .bind(s)
        .execute(&app.db)
        .await
        .unwrap();
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM url_alias WHERE id = $1")
                .bind(alias)
                .execute(&pool)
                .await;
        });

        // A copy of an item in another tenant.
        let tenant = Uuid::now_v7();
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $3)")
            .bind(tenant)
            .bind("b441 other tenant")
            .bind(format!("b441_{}", unique()))
            .execute(&app.db)
            .await
            .unwrap();
        let foreign = page(app, LIVE_STAGE_ID, user, "b441 set aside foreign").await;
        // Content names an author of its own tenant: the anonymous account is
        // every tenant's.
        sqlx::query("UPDATE item SET tenant_id = $1, author_id = $3 WHERE id = $2")
            .bind(tenant)
            .bind(foreign.id)
            .bind(Uuid::nil())
            .execute(&app.db)
            .await
            .unwrap();
        let pool = app.db.clone();
        let foreign_id = foreign.id;
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(foreign_id)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM tenant WHERE id = $1")
                .bind(tenant)
                .execute(&pool)
                .await;
        });
        let detached = insert_copy(app, s, foreign.id, user, "b441 set aside detached", now).await;

        let set_aside: serde_json::Value =
            sqlx::query_scalar("SELECT stage_set_aside_unconvertible_copies($1)")
                .bind(s)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(
            set_aside,
            serde_json::json!({"copies_deleted_by_their_stage": 1, "copies_of_another_tenant": 1})
        );
        let converted: serde_json::Value =
            sqlx::query_scalar("SELECT stage_retire_item_copies($1)")
                .bind(s)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(converted["copies"], 0, "{converted}");

        let exists = |id: Uuid| {
            let pool = app.db.clone();
            async move {
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM item WHERE id = $1")
                    .bind(id)
                    .fetch_one(&pool)
                    .await
                    .unwrap()
            }
        };
        assert_eq!(exists(deleted).await, 0, "the deleted copy is gone");
        assert!(
            pointer(&app.db, s, original.id).await.is_none(),
            "never a revision"
        );
        assert!(
            !alias_exists(app, alias).await,
            "its stage alias went with it"
        );
        let group: Uuid = sqlx::query_scalar("SELECT item_group_id FROM item WHERE id = $1")
            .bind(detached)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(group, detached, "the foreign copy is its own item now");
        assert!(pointer(&app.db, s, foreign.id).await.is_none());
        let foreign_revisions: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM item_revision WHERE item_id = $1 AND stage_id IS NOT NULL",
        )
        .bind(foreign.id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(
            foreign_revisions, 0,
            "nothing written to the other tenant's item"
        );
    });
}

// =============================================================================
// The latest revision's cost
// =============================================================================

/// The latest Live revision reads a bounded number of revision rows,
/// however many revisions the item has made on Live and however many a
/// stage left unpublished.
#[test]
fn the_latest_revision_reads_a_bounded_number_of_revisions() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441lb").await;
        let (user, _) = admin(app, "b441lb").await;
        let item = page(app, LIVE_STAGE_ID, user, "b441 bounded").await;
        // 300 Live revisions, then 300 unpublished stage revisions after them.
        sqlx::query(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, stage_id) \
             SELECT gen_random_uuid(), $1, $2, 'r', 1, '{}', 1000 + g, \
                    CASE WHEN g > 300 THEN $3::uuid END \
             FROM generate_series(1, 600) g",
        )
        .bind(item.id)
        .bind(user)
        .bind(s)
        .execute(&app.db)
        .await
        .unwrap();
        sqlx::query("ANALYZE item_revision")
            .execute(&app.db)
            .await
            .unwrap();

        let plan: serde_json::Value = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "EXPLAIN (ANALYZE, FORMAT JSON) {}",
            Item::latest_revision_sql()
        )))
        .bind(item.id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        fn revision_rows(node: &serde_json::Value) -> f64 {
            let own = if node["Relation Name"] == "item_revision" {
                node["Actual Rows"].as_f64().unwrap_or(0.0)
                    * node["Actual Loops"].as_f64().unwrap_or(1.0)
                    + node["Rows Removed by Filter"].as_f64().unwrap_or(0.0)
            } else {
                0.0
            };
            own + node["Plans"]
                .as_array()
                .map_or(0.0, |plans| plans.iter().map(revision_rows).sum())
        }
        let read = revision_rows(&plan[0]["Plan"]);
        assert!(read <= 4.0, "{read} revision rows read: {plan:#}");
    });
}

/// A stage converted after menu links are items: its link to a copy leads to the
/// original, in the item, its revision and the reference index; its link to a
/// copy it deletes goes, and what was under that one is at the top level. A link
/// of another stage to the same copy keeps its address, as it did in the table.
#[test]
fn a_stage_converted_late_keeps_its_menu_links() {
    run_test(async {
        let app = shared_app().await;
        let s = stage(app, "b441ml").await;
        let (user, _) = admin(app, "b441ml").await;
        let now = chrono::Utc::now().timestamp();
        let marker = unique();
        let menu = format!("b441ml_{marker}");
        let kept = page(app, LIVE_STAGE_ID, user, "b441 link kept").await;
        let kept_copy = insert_copy(app, s, kept.id, user, "b441 link kept copy", now + 5).await;
        let dropped = page(app, LIVE_STAGE_ID, user, "b441 link dropped").await;
        let dropped_copy =
            insert_copy(app, s, dropped.id, user, "b441 link dropped copy", now).await;
        sqlx::query(
            "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at) \
             VALUES ($1, 'item', $2, $3)",
        )
        .bind(s)
        .bind(dropped_copy.to_string())
        .bind(now)
        .execute(&app.db)
        .await
        .unwrap();

        let link = |path: String, stage_id: Uuid, parent_id: Option<Uuid>| Link {
            parent_id,
            stage_id,
            ..Link::new(DEFAULT_TENANT_ID, &menu, &path, "b441 staged link")
        };
        let to_kept = link(format!("/item/{kept_copy}"), s, None);
        // Written without dashes, so it is kept as an address.
        let to_kept_plain = link(format!("/item/{}", kept_copy.simple()), s, None);
        let elsewhere = link(format!("/item/{kept_copy}"), LIVE_STAGE_ID, None);
        let to_dropped = link(format!("/item/{dropped_copy}"), s, None);
        let under = link("/b441-under".to_string(), s, Some(to_dropped.id));
        let pool = app.db.clone();
        let name = menu.clone();
        defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM item WHERE kind = 7 AND menu_name = $1",
                "DELETE FROM menu WHERE name = $1",
            ] {
                sqlx::query(sql)
                    .bind(&name)
                    .execute(&pool)
                    .await
                    .expect("remove the links and their menu");
            }
        });
        menu_links::put(
            &app.db,
            &[
                to_kept.clone(),
                to_kept_plain.clone(),
                elsewhere.clone(),
                to_dropped.clone(),
                under.clone(),
            ],
        )
        .await;

        let _: serde_json::Value =
            sqlx::query_scalar("SELECT stage_set_aside_unconvertible_copies($1)")
                .bind(s)
                .fetch_one(&app.db)
                .await
                .unwrap();
        let report: serde_json::Value = sqlx::query_scalar("SELECT stage_retire_item_copies($1)")
            .bind(s)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(report["menu_links_repointed"], 2, "{report}");

        let stored: std::collections::BTreeMap<Uuid, (String, Option<Uuid>, bool)> =
            sqlx::query_as::<_, (Uuid, String, Option<Uuid>, bool)>(menu_links::sql(
                "SELECT l.id, l.written_path, l.parent_id, r.fields = i.fields \
                 FROM {links} l JOIN item i ON i.id = l.id \
                 JOIN item_revision r ON r.id = i.current_revision_id WHERE l.menu_name = $1",
            ))
            .bind(&menu)
            .fetch_all(&app.db)
            .await
            .unwrap()
            .into_iter()
            .map(|(id, path, parent, same)| (id, (path, parent, same)))
            .collect();
        let original = format!("/item/{}", kept.id);
        let expected = std::collections::BTreeMap::from([
            (to_kept.id, (original.clone(), None, true)),
            (to_kept_plain.id, (original, None, true)),
            (elsewhere.id, (elsewhere.path.clone(), None, true)),
            (under.id, (under.path.clone(), None, true)),
        ]);
        assert_eq!(stored, expected);
        let mut refer: Vec<Uuid> = sqlx::query_scalar(
            "SELECT source_id FROM item_reference WHERE target_id = $1 AND field = 'link'",
        )
        .bind(kept.id)
        .fetch_all(&app.db)
        .await
        .unwrap();
        refer.sort();
        let mut both = vec![to_kept.id, to_kept_plain.id];
        both.sort();
        assert_eq!(refer, both, "the original knows the links that lead to it");
    });
}
