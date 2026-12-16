#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! Editing in a stage (B431): the stage indicator and switcher on every admin
//! page, the preview banner on front end pages, the notices on the item edit
//! form and after a save, and the content list's Stage column and "Changed
//! in stage" filter. Through real requests with a real session and CSRF
//! token.
//!
//! Each test seeds its own stages, items and users, and removes them when it
//! ends. Nothing here blocks an edit: every notice is asserted beside a form
//! that still saves.
//!
//! Requires Postgres and Redis; runs in CI.

mod common;

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, extract_cookies, run_test, shared_app};
use sqlx::PgPool;
use tracing::instrument::WithSubscriber;
use tracing_subscriber::layer::SubscriberExt;
use uuid::Uuid;

use trovato_kernel::models::stage::{CreateStage, LIVE_STAGE_ID, Stage};

// =============================================================================
// Requests
// =============================================================================

/// The id of the indicator's switch form, on every admin page.
const SWITCH_FORM: &str = "stage_switch_form";
/// Where the switch form posts.
const SWITCH_ACTION: &str = "/admin/stage/select";

async fn body_text(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

fn cookies_after(cookies: &str, response: &axum::response::Response) -> String {
    let refreshed = extract_cookies(response);
    if refreshed.is_empty() {
        cookies.to_string()
    } else {
        refreshed
    }
}

fn html_unescape(value: &str) -> String {
    value
        .replace("&#x2F;", "/")
        .replace("&#x27;", "'")
        .replace("&quot;", "\"")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

async fn get(app: &TestApp, cookies: &str, path: &str) -> (StatusCode, String, String) {
    let response = app
        .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let cookies = cookies_after(cookies, &response);
    (status, cookies, html_unescape(&body_text(response).await))
}

async fn get_ok(app: &TestApp, cookies: &str, path: &str) -> String {
    let (status, _, body) = get(app, cookies, path).await;
    assert_eq!(status, StatusCode::OK, "GET {path} should render: {body}");
    body
}

fn encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char);
            }
            _ => out.push_str(&format!("%{byte:02X}")),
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
    let body = fields
        .iter()
        .map(|(k, v)| format!("{}={}", encode(k), encode(v)))
        .collect::<Vec<_>>()
        .join("&");
    app.request_with_cookies(
        Request::post(path)
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(body))
            .unwrap(),
        cookies,
    )
    .await
}

fn location(response: &axum::response::Response) -> String {
    response
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

fn inputs(html: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut rest = html;
    while let Some(at) = rest.find("<input") {
        let tail = &rest[at..];
        let end = tail.find('>').map_or(tail.len(), |e| e + 1);
        out.push(&tail[..end]);
        rest = &tail[end..];
    }
    out
}

fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let needle = format!(" {name}=\"");
    let at = tag.find(&needle)? + needle.len();
    let end = tag[at..].find('"')? + at;
    Some(&tag[at..end])
}

/// The hidden inputs of form `form_id` as rendered: what a browser posts
/// beside the choices the person makes.
fn hidden_fields(html: &str, form_id: &str) -> Vec<(String, String)> {
    let form = common::form_in(html, form_id)
        .unwrap_or_else(|| panic!("the page must carry the form {form_id}: {html}"));
    inputs(form)
        .into_iter()
        .filter(|tag| attr(tag, "type") == Some("hidden"))
        .filter_map(|tag| {
            Some((
                attr(tag, "name")?.to_string(),
                attr(tag, "value").unwrap_or_default().to_string(),
            ))
        })
        .collect()
}

/// The CSRF token of `cookies`'s session, from a page's meta tag.
async fn csrf(app: &TestApp, cookies: &str) -> String {
    let (_, _, html) = get(app, cookies, "/user/profile").await;
    let pos = html.find("csrf-token").expect("csrf-token meta tag");
    let start = html[pos..].find("content=\"").map(|p| pos + p + 9).unwrap();
    let end = html[start..].find('"').map(|p| start + p).unwrap();
    html[start..end].to_string()
}

/// Make `stage` the session's stage through the JSON endpoint, which stays.
async fn switch_stage(app: &TestApp, cookies: &str, stage: Uuid) {
    let token = csrf(app, cookies).await;
    let status = app
        .request_with_cookies(
            Request::post("/admin/stage/switch")
                .header("content-type", "application/json")
                .header("x-csrf-token", token)
                .body(Body::from(
                    serde_json::json!({ "stage_id": stage.to_string() }).to_string(),
                ))
                .unwrap(),
            cookies,
        )
        .await
        .status();
    assert!(status.is_success(), "switch to the stage: {status}");
}

/// The session's stage as `GET /admin/stage/current` reports it.
async fn current_stage(app: &TestApp, cookies: &str) -> Option<String> {
    let (status, _, body) = get(app, cookies, "/admin/stage/current").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let value: serde_json::Value = serde_json::from_str(&body).expect("json");
    value["active_stage"].as_str().map(str::to_string)
}

// =============================================================================
// Seeding: real rows, each removed when the test ends
// =============================================================================

async fn create_user(pool: &PgPool, prefix: &str) -> (Uuid, String) {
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
    (id, name)
}

/// An item row of type `page` and its first revision, made by `author` at
/// `at`.
async fn insert_item(
    pool: &PgPool,
    stage: Uuid,
    author: Uuid,
    title: &str,
    body: &str,
    at: i64,
) -> Uuid {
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
    add_revision(pool, id, author, title, body, at).await;
    id
}

fn body_fields(body: &str) -> serde_json::Value {
    serde_json::json!({ "field_b431_note": body })
}

/// A new current revision of `item`, as an edit on Live makes: `changed`
/// moves too.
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
    .bind(body_fields(body))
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
    .bind(body_fields(body))
    .bind(item)
    .execute(pool)
    .await
    .expect("set current revision");
    revision
}

/// A pending revision of `item` in `stage`, made at `at`, based on the
/// item's current revision then.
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
    .bind(body_fields("staged"))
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

/// A deletion of `item` recorded on `stage` at `at`.
async fn record_deletion(pool: &PgPool, stage: Uuid, item: Uuid, author: Uuid, at: i64) {
    sqlx::query(
        "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at, deleted_by) \
         VALUES ($1, 'item', $2, $3, $4)",
    )
    .bind(stage)
    .bind(item.to_string())
    .bind(at)
    .bind(author)
    .execute(pool)
    .await
    .expect("record the deletion");
    // Removed before its author, whom it references, whatever order the
    // stage and the author were made in.
    let cleanup_pool = pool.clone();
    common::defer_cleanup(move || async move {
        sqlx::query(
            "DELETE FROM stage_deletion WHERE stage_id = $1 AND entity_type = 'item' AND entity_id = $2",
        )
        .bind(stage)
        .bind(item.to_string())
        .execute(&cleanup_pool)
        .await
        .ok();
    });
}

/// A stage, removed with everything recorded on it when the test ends.
async fn create_stage(pool: &PgPool, prefix: &str) -> Stage {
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
    let stage_id = stage.id;
    let cleanup_pool = pool.clone();
    common::defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM item WHERE stage_id = $1",
            "DELETE FROM stage_publish WHERE stage_id = $1",
            "DELETE FROM stage_deletion WHERE stage_id = $1",
            "DELETE FROM stage_item_revision WHERE stage_id = $1",
            "DELETE FROM item_revision WHERE stage_id = $1",
            "DELETE FROM category_tag WHERE id = $1 AND category_id = 'stages'",
        ] {
            sqlx::query(sql)
                .bind(stage_id)
                .execute(&cleanup_pool)
                .await
                .ok();
        }
    });
    stage
}

/// A signed-in administrator (who holds `use stages` and `publish stages`
/// implicitly), removed when the test ends.
async fn admin_session(app: &TestApp) -> String {
    let name = format!("b431adm_{}", Uuid::now_v7().simple());
    app.create_test_admin(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let pool = app.db.clone();
    let cleanup_name = name.clone();
    common::defer_cleanup(move || async move {
        sqlx::query("DELETE FROM users WHERE name = $1")
            .bind(cleanup_name)
            .execute(&pool)
            .await
            .ok();
    });
    app.login(&name, "test-password-123").await
}

/// A signed-in editor holding exactly `permissions`, removed when the test
/// ends.
async fn editor_session(app: &TestApp, prefix: &str, permissions: &[&str]) -> String {
    let (id, cookies) = common::user_holding(app, prefix, permissions).await;
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await
            .ok();
    });
    cookies
}

/// The day and month of `at`, as the notices write a date, as the publish
/// screen does: UTC, with the year only when it is not this one.
fn day_month(at: i64) -> String {
    use chrono::Datelike;
    let date = chrono::DateTime::from_timestamp(at, 0).unwrap();
    if date.year() == chrono::Utc::now().year() {
        date.format("%-d %B").to_string()
    } else {
        date.format("%-d %B %Y").to_string()
    }
}

// =============================================================================
// The indicator and the switcher
// =============================================================================

/// Every admin page tells a `use stages` user, in words, where they work,
/// and carries a switch form with a select of the stages and a Switch
/// button; in a stage a publisher also gets a link to its review page.
#[test]
fn an_admin_page_names_the_current_stage_and_carries_a_switcher() {
    run_test(async {
        let app = shared_app().await;
        let stage = create_stage(&app.db, "b431ind").await;
        let cookies = admin_session(app).await;

        let on_live = get_ok(app, &cookies, "/admin/content").await;
        assert!(on_live.contains("Editing Live"), "{on_live}");
        let form = common::form_in(&on_live, SWITCH_FORM)
            .unwrap_or_else(|| panic!("the switch form must be on the page: {on_live}"));
        assert!(
            form.contains(&format!("action=\"{SWITCH_ACTION}\"")),
            "{form}"
        );
        assert!(form.contains("method=\"post\""), "{form}");
        assert!(form.contains("<select"), "{form}");
        assert!(
            form.contains(&format!("value=\"{}\"", stage.id)),
            "the select offers the stage: {form}"
        );
        assert!(form.contains(&stage.label), "{form}");
        assert!(form.contains("Switch"), "{form}");
        assert!(form.contains("name=\"_token\""), "{form}");

        switch_stage(app, &cookies, stage.id).await;
        let in_stage = get_ok(app, &cookies, "/admin/content").await;
        assert!(
            in_stage.contains(&format!("Editing in: {}", stage.label))
                || in_stage.contains(&format!("Editing in: <strong>{}</strong>", stage.label)),
            "the indicator names the stage in words: {in_stage}"
        );
        assert!(!in_stage.contains("Editing Live"), "{in_stage}");
        // A publisher is offered the stage's review, with its counts.
        assert!(
            in_stage.contains(&format!("href=\"/admin/content/stages/{}\"", stage.id)),
            "{in_stage}"
        );
        assert!(
            in_stage.contains("Review and publish (0 changes, 0 need a decision)"),
            "{in_stage}"
        );

        // Another admin page carries the same indicator.
        let people = get_ok(app, &cookies, "/admin/people").await;
        assert!(people.contains("Editing in:"), "{people}");
        assert!(people.contains(&stage.label), "{people}");
    });
}

/// Someone without `use stages` sees no indicator and no switcher.
#[test]
fn an_admin_page_has_no_indicator_without_use_stages() {
    run_test(async {
        let app = shared_app().await;
        let cookies = editor_session(
            app,
            "b431nostage",
            &["access administration pages", "access content overview"],
        )
        .await;
        let page = get_ok(app, &cookies, "/admin/content").await;
        assert!(!page.contains("Editing Live"), "{page}");
        assert!(common::form_in(&page, SWITCH_FORM).is_none(), "{page}");
    });
}

/// The switch form works without JavaScript: a plain form post with its
/// token changes the session's stage and lands back on the page it was
/// posted from. A post without a valid token changes nothing.
#[test]
fn switching_by_the_form_changes_the_session_stage_and_returns() {
    run_test(async {
        let app = shared_app().await;
        let stage = create_stage(&app.db, "b431sw").await;
        let cookies = admin_session(app).await;
        assert_eq!(current_stage(app, &cookies).await, None);

        let page = get_ok(app, &cookies, "/admin/people").await;
        let mut fields = hidden_fields(&page, SWITCH_FORM);
        assert!(
            fields.iter().any(|(k, _)| k == "_token"),
            "the form carries its token: {fields:?}"
        );
        fields.push(("stage_id".to_string(), stage.id.to_string()));

        // Without the token: refused, the session keeps Live.
        let forged: Vec<(String, String)> = fields
            .iter()
            .filter(|(k, _)| k != "_token")
            .cloned()
            .collect();
        let refused = post_form(app, &cookies, SWITCH_ACTION, &forged).await;
        assert!(
            !refused.status().is_redirection(),
            "a post without a token is refused: {}",
            refused.status()
        );
        assert_eq!(current_stage(app, &cookies).await, None);

        let response = post_form(app, &cookies, SWITCH_ACTION, &fields).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(location(&response), "/admin/people");
        assert_eq!(
            current_stage(app, &cookies).await,
            Some(stage.id.to_string())
        );

        // And back to Live, by the same form.
        let page = get_ok(app, &cookies, "/admin/people").await;
        let mut fields = hidden_fields(&page, SWITCH_FORM);
        fields.push(("stage_id".to_string(), LIVE_STAGE_ID.to_string()));
        let response = post_form(app, &cookies, SWITCH_ACTION, &fields).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(current_stage(app, &cookies).await, None);
    });
}

// =============================================================================
// The preview banner
// =============================================================================

/// A front end page viewed in a stage says so, with a way back to Live;
/// on Live, and for an anonymous visitor, there is no banner.
#[test]
fn a_front_end_page_in_a_stage_shows_the_preview_banner_and_live_never_does() {
    run_test(async {
        let app = shared_app().await;
        let stage = create_stage(&app.db, "b431ban").await;
        let (author, _) = create_user(&app.db, "b431ban").await;
        let now = chrono::Utc::now().timestamp();
        let item = insert_item(
            &app.db,
            LIVE_STAGE_ID,
            author,
            "B431 banner page",
            "Words",
            now - 100,
        )
        .await;
        let path = format!("/item/{item}");
        let banner = format!("You are previewing {}. Visitors see Live.", stage.label);
        let cookies = admin_session(app).await;

        let on_live = get_ok(app, &cookies, &path).await;
        assert!(!on_live.contains("You are previewing"), "{on_live}");

        switch_stage(app, &cookies, stage.id).await;
        let in_stage = get_ok(app, &cookies, &path).await;
        assert!(in_stage.contains(&banner), "{in_stage}");
        assert!(in_stage.contains("Switch to Live"), "{in_stage}");
        assert!(in_stage.contains("Review and publish"), "{in_stage}");

        let anonymous = get_ok(app, "", &path).await;
        assert!(!anonymous.contains("You are previewing"), "{anonymous}");
    });
}

// =============================================================================
// The edit form's notices, and the flash after a save
// =============================================================================

/// In a stage, the edit form of an item Live changed after the stage's
/// edit says who changed Live and when, and that the publish will ask.
#[test]
fn the_edit_form_in_a_stage_says_when_live_changed_after_staging() {
    run_test(async {
        let app = shared_app().await;
        let stage = create_stage(&app.db, "b431lm").await;
        let (author, author_name) = create_user(&app.db, "b431anna").await;
        let now = chrono::Utc::now().timestamp();
        let item = insert_item(
            &app.db,
            LIVE_STAGE_ID,
            author,
            "B431 live modified",
            "Original",
            now - 1000,
        )
        .await;
        add_pending(
            &app.db,
            stage.id,
            item,
            author,
            "B431 live modified",
            now - 500,
        )
        .await;
        add_revision(
            &app.db,
            item,
            author,
            "B431 live modified",
            "Edited on Live",
            now - 100,
        )
        .await;
        let cookies = admin_session(app).await;
        switch_stage(app, &cookies, stage.id).await;

        let form = get_ok(app, &cookies, &format!("/admin/content/{item}/edit")).await;
        let notice = format!(
            "Live was edited after this change was staged ({author_name}, {}). \
             Publishing will ask whether to keep Live's edit or this one.",
            day_month(now - 100)
        );
        assert!(form.contains(&notice), "{notice} not in {form}");
        // A notice, never a block: the form still offers Save.
        assert!(
            form.contains("name=\"op\"") && form.contains(">Save<"),
            "{form}"
        );
    });
}

/// In a stage, the edit form of an item another stage also changes names
/// that stage.
#[test]
fn the_edit_form_in_a_stage_names_another_stage_that_changes_the_item() {
    run_test(async {
        let app = shared_app().await;
        let autumn = create_stage(&app.db, "b431aut").await;
        let spring = create_stage(&app.db, "b431spr").await;
        let (author, _) = create_user(&app.db, "b431xs").await;
        let now = chrono::Utc::now().timestamp();
        let item = insert_item(
            &app.db,
            LIVE_STAGE_ID,
            author,
            "B431 cross stage",
            "Original",
            now - 1000,
        )
        .await;
        add_pending(
            &app.db,
            spring.id,
            item,
            author,
            "B431 cross stage",
            now - 500,
        )
        .await;
        add_pending(
            &app.db,
            autumn.id,
            item,
            author,
            "B431 cross stage",
            now - 400,
        )
        .await;
        let cookies = admin_session(app).await;
        switch_stage(app, &cookies, spring.id).await;

        let form = get_ok(app, &cookies, &format!("/admin/content/{item}/edit")).await;
        assert!(
            form.contains(&format!("Also changed in {}.", autumn.label)),
            "{form}"
        );
        assert!(!form.contains("Live was edited after"), "{form}");
    });
}

/// On Live, the edit form of an item a stage changes says so, and that
/// publishing that stage will ask whether to keep this edit.
#[test]
fn the_edit_form_on_live_names_the_stage_that_changes_the_item() {
    run_test(async {
        let app = shared_app().await;
        let spring = create_stage(&app.db, "b431onl").await;
        let (author, _) = create_user(&app.db, "b431onl").await;
        let now = chrono::Utc::now().timestamp();
        let item = insert_item(
            &app.db,
            LIVE_STAGE_ID,
            author,
            "B431 staged elsewhere",
            "Original",
            now - 1000,
        )
        .await;
        add_pending(
            &app.db,
            spring.id,
            item,
            author,
            "B431 staged elsewhere",
            now - 500,
        )
        .await;
        let cookies = admin_session(app).await;

        let form = get_ok(app, &cookies, &format!("/admin/content/{item}/edit")).await;
        assert!(
            form.contains(&format!(
                "Also changed in {}. Publishing that stage will ask whether to keep this edit.",
                spring.label
            )),
            "{form}"
        );
        assert!(
            form.contains("name=\"op\"") && form.contains(">Save<"),
            "{form}"
        );
    });
}

/// An editor without `use stages` is told an item is changed in another
/// stage, and never which.
#[test]
fn a_stage_the_viewer_may_not_use_is_never_named() {
    run_test(async {
        let app = shared_app().await;
        let spring = create_stage(&app.db, "b431hid").await;
        let (author, _) = create_user(&app.db, "b431hid").await;
        let now = chrono::Utc::now().timestamp();
        let item = insert_item(
            &app.db,
            LIVE_STAGE_ID,
            author,
            "B431 hidden stage",
            "Original",
            now - 1000,
        )
        .await;
        add_pending(
            &app.db,
            spring.id,
            item,
            author,
            "B431 hidden stage",
            now - 500,
        )
        .await;
        let cookies = editor_session(
            app,
            "b431hid",
            &[
                "access administration pages",
                "access content overview",
                "edit any content",
                "edit any page content",
            ],
        )
        .await;

        let form = get_ok(app, &cookies, &format!("/admin/content/{item}/edit")).await;
        assert!(
            form.contains(
                "Also changed in another stage. Publishing that stage will ask whether to keep this edit."
            ),
            "{form}"
        );
        assert!(!form.contains(&spring.label), "{form}");
        assert!(!form.contains(&spring.machine_name), "{form}");
    });
}

/// A save in a stage says where it went and that Live does not have it yet.
#[test]
fn a_save_in_a_stage_says_it_is_not_on_live_until_published() {
    run_test(async {
        let app = shared_app().await;
        // Signed in first, so removed last: the stage's rows name this
        // editor until the stage's own cleanup removes them.
        let cookies = admin_session(app).await;
        let spring = create_stage(&app.db, "b431sv").await;
        let (author, _) = create_user(&app.db, "b431sv").await;
        let now = chrono::Utc::now().timestamp();
        let item = insert_item(
            &app.db,
            LIVE_STAGE_ID,
            author,
            "B431 saved in a stage",
            "Original",
            now - 1000,
        )
        .await;
        switch_stage(app, &cookies, spring.id).await;

        let path = format!("/admin/content/{item}/edit");
        let (_, cookies, form) = get(app, &cookies, &path).await;
        let mut fields = hidden_fields(&form, "item_edit_page");
        fields.push((
            "title".to_string(),
            "B431 saved in a stage, staged".to_string(),
        ));
        fields.push(("url_alias".to_string(), String::new()));
        fields.push(("op".to_string(), "Save".to_string()));
        let response = post_form(app, &cookies, &path, &fields).await;
        assert!(
            response.status().is_redirection(),
            "the save goes through: {}",
            response.status()
        );
        let cookies = cookies_after(&cookies, &response);
        let next = location(&response);
        let landed = get_ok(app, &cookies, &next).await;
        assert!(
            landed.contains(&format!(
                "Saved in {}. Not on Live until the stage is published.",
                spring.label
            )),
            "{landed}"
        );
        // And Live still has its own version.
        let live_title: String = sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
            .bind(item)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(live_title, "B431 saved in a stage");
        let pending: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM stage_item_revision WHERE stage_id = $1 AND item_id = $2",
        )
        .bind(spring.id)
        .bind(item)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(pending, 1, "the save is a pending revision in the stage");
    });
}

// =============================================================================
// The content list
// =============================================================================

/// The rows of the content list's table body, each as its HTML.
fn rows(html: &str) -> Vec<&str> {
    let Some(start) = html.find("<tbody") else {
        return Vec::new();
    };
    let end = html[start..]
        .find("</tbody>")
        .map_or(html.len(), |e| e + start);
    html[start..end].split("<tr").skip(1).collect()
}

/// "Changed in stage" lists only the items that stage changes: its new
/// items, its pending revisions and its deletions; the Stage column says
/// where each row lives, and a row with a conflict carries a text marker.
#[test]
fn the_changed_in_stage_filter_lists_only_that_stages_items() {
    run_test(async {
        let app = shared_app().await;
        let spring = create_stage(&app.db, "b431flt").await;
        let autumn = create_stage(&app.db, "b431fla").await;
        let (author, _) = create_user(&app.db, "b431flt").await;
        let now = chrono::Utc::now().timestamp();
        let marker = format!("b431f{}", &Uuid::now_v7().simple().to_string()[20..]);
        let new_item = insert_item(
            &app.db,
            spring.id,
            author,
            &format!("{marker} new"),
            "New",
            now - 500,
        )
        .await;
        let revised = insert_item(
            &app.db,
            LIVE_STAGE_ID,
            author,
            &format!("{marker} revised"),
            "Original",
            now - 1000,
        )
        .await;
        add_pending(
            &app.db,
            spring.id,
            revised,
            author,
            &format!("{marker} revised"),
            now - 500,
        )
        .await;
        add_pending(
            &app.db,
            autumn.id,
            revised,
            author,
            &format!("{marker} revised"),
            now - 400,
        )
        .await;
        let doomed = insert_item(
            &app.db,
            LIVE_STAGE_ID,
            author,
            &format!("{marker} doomed"),
            "Doomed",
            now - 1000,
        )
        .await;
        record_deletion(&app.db, spring.id, doomed, author, now - 300).await;
        let untouched = insert_item(
            &app.db,
            LIVE_STAGE_ID,
            author,
            &format!("{marker} untouched"),
            "Untouched",
            now - 1000,
        )
        .await;
        let elsewhere = insert_item(
            &app.db,
            LIVE_STAGE_ID,
            author,
            &format!("{marker} elsewhere"),
            "Elsewhere",
            now - 1000,
        )
        .await;
        add_pending(
            &app.db,
            autumn.id,
            elsewhere,
            author,
            &format!("{marker} elsewhere"),
            now - 400,
        )
        .await;
        let cookies = admin_session(app).await;

        let all = get_ok(app, &cookies, &format!("/admin/content?q={marker}")).await;
        assert!(
            all.contains(">Stage<"),
            "the list has a Stage column: {all}"
        );
        assert_eq!(rows(&all).len(), 5, "{all}");
        // The filter offers each stage.
        assert!(all.contains("name=\"changed_in\""), "{all}");
        assert!(all.contains(&spring.label), "{all}");

        let filtered = get_ok(
            app,
            &cookies,
            &format!("/admin/content?q={marker}&changed_in={}", spring.id),
        )
        .await;
        let shown = rows(&filtered);
        assert_eq!(shown.len(), 3, "{filtered}");
        for id in [new_item, revised, doomed] {
            assert!(
                filtered.contains(&id.to_string()),
                "{id} missing: {filtered}"
            );
        }
        for id in [untouched, elsewhere] {
            assert!(
                !filtered.contains(&id.to_string()),
                "{id} shown: {filtered}"
            );
        }
        // The new item lives on the stage, the others on Live.
        let row_of = |id: Uuid| {
            shown
                .iter()
                .find(|r| r.contains(&id.to_string()))
                .copied()
                .unwrap()
        };
        assert!(row_of(new_item).contains(&spring.label), "{filtered}");
        assert!(row_of(revised).contains("Live"), "{filtered}");
        // Two stages change `revised`: its row is marked in words.
        assert!(
            row_of(revised).contains("Needs a decision"),
            "{}",
            row_of(revised)
        );
        assert!(!row_of(new_item).contains("Needs a decision"), "{filtered}");
    });
}

struct Events(Arc<Mutex<Vec<String>>>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Events {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        self.0
            .lock()
            .unwrap()
            .push(event.metadata().target().to_string());
    }
}

/// The `sqlx::query` statements a GET of `path` issues.
async fn statements_of(app: &TestApp, cookies: &str, path: &str) -> usize {
    common::scoped_subscribers_see_every_callsite();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let subscriber = tracing_subscriber::registry().with(Events(seen.clone()));
    let (status, _, body) = get(app, cookies, path).with_subscriber(subscriber).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let count = seen
        .lock()
        .unwrap()
        .iter()
        .filter(|t| *t == "sqlx::query")
        .count();
    assert!(count > 0, "setup: the capture saw no statement");
    count
}

/// The Stage column costs a bounded number of statements for the page, not
/// one per row: a page of ten staged rows costs what a page of one does.
#[test]
fn the_content_list_stage_column_costs_no_query_per_row() {
    run_test(async {
        let app = shared_app().await;
        let spring = create_stage(&app.db, "b431qc").await;
        let autumn = create_stage(&app.db, "b431qd").await;
        let (author, _) = create_user(&app.db, "b431qc").await;
        let now = chrono::Utc::now().timestamp();
        let tag = &Uuid::now_v7().simple().to_string()[20..];
        let one = format!("b431one{tag}");
        let ten = format!("b431ten{tag}");
        let item = insert_item(&app.db, LIVE_STAGE_ID, author, &one, "One", now - 1000).await;
        add_pending(&app.db, spring.id, item, author, &one, now - 500).await;
        for n in 0..10 {
            let title = format!("{ten} {n}");
            let item = insert_item(&app.db, LIVE_STAGE_ID, author, &title, "Ten", now - 1000).await;
            add_pending(&app.db, spring.id, item, author, &title, now - 500).await;
            add_pending(&app.db, autumn.id, item, author, &title, now - 400).await;
        }
        let cookies = admin_session(app).await;
        let one_path = format!("/admin/content?q={one}");
        let ten_path = format!("/admin/content?q={ten}");
        // Warm every cache the page reads, then measure.
        let page = get_ok(app, &cookies, &ten_path).await;
        assert_eq!(rows(&page).len(), 10, "{page}");
        assert!(page.contains(&spring.label), "{page}");
        get_ok(app, &cookies, &one_path).await;
        // Another process on the database can clear a cache between the warm
        // up and a measurement, which only ever adds statements: each page is
        // measured five times, interleaved, and its fewest is its cost.
        let (mut one_count, mut ten_count) = (usize::MAX, usize::MAX);
        for _ in 0..5 {
            one_count = one_count.min(statements_of(app, &cookies, &one_path).await);
            ten_count = ten_count.min(statements_of(app, &cookies, &ten_path).await);
        }
        assert!(
            ten_count < one_count + 5,
            "ten staged rows cost {ten_count} statements, one cost {one_count}: \
             the Stage column must not query per row"
        );
    });
}

// =============================================================================
// The notices and the publish screen agree
// =============================================================================

/// Every item conflict a stage's review reports, as `(item, code)`.
fn review_conflicts(
    review: &trovato_kernel::stage::review::StageReview,
) -> std::collections::BTreeSet<(String, String)> {
    review
        .conflicts
        .iter()
        .filter(|c| c.entity_type == "item")
        .map(|c| (c.entity_id.clone(), format!("{:?}", c.code)))
        .collect()
}

/// Every conflict `item_stage_status` reports for `stage`, as `(item, code)`.
fn status_conflicts(
    status: &trovato_kernel::stage::ItemStageStatus,
    items: &[Uuid],
    stage: Uuid,
) -> std::collections::BTreeSet<(String, String)> {
    let mut out = std::collections::BTreeSet::new();
    for item in items {
        for entry in status.of(*item) {
            if entry.stage_id == stage && entry.item_id == *item {
                for code in &entry.conflicts {
                    out.insert((item.to_string(), format!("{code:?}")));
                }
            }
        }
    }
    out
}

/// On one seeded pair of stages holding each kind of item change (a new
/// item, a pending revision Live changed since, a pending revision the
/// other stage also has, a deletion the other stage also revises, a
/// deletion Live changed since, and a change with no conflict), the status
/// call reports for each stage exactly the item conflicts its review does:
/// the edit form and the content list never disagree with the publish
/// screen.
#[test]
fn the_item_status_and_the_review_report_the_same_conflicts() {
    run_test(async {
        use trovato_kernel::stage::review::resolution_from;
        use trovato_kernel::tap::UserContext;

        let app = shared_app().await;
        let b = create_stage(&app.db, "b431agb").await;
        let a = create_stage(&app.db, "b431aga").await;
        let (author, _) = create_user(&app.db, "b431ag").await;
        let now = chrono::Utc::now().timestamp();

        let new_item = insert_item(&app.db, a.id, author, "B431 ag new", "New", now - 500).await;
        let modified = insert_item(
            &app.db,
            LIVE_STAGE_ID,
            author,
            "B431 ag mod",
            "x",
            now - 1000,
        )
        .await;
        add_pending(&app.db, a.id, modified, author, "B431 ag mod", now - 500).await;
        add_revision(&app.db, modified, author, "B431 ag mod", "Live", now - 100).await;
        let crossed = insert_item(
            &app.db,
            LIVE_STAGE_ID,
            author,
            "B431 ag cross",
            "x",
            now - 1000,
        )
        .await;
        add_pending(&app.db, a.id, crossed, author, "B431 ag cross", now - 500).await;
        add_pending(&app.db, b.id, crossed, author, "B431 ag cross", now - 400).await;
        let doomed = insert_item(
            &app.db,
            LIVE_STAGE_ID,
            author,
            "B431 ag doomed",
            "x",
            now - 1000,
        )
        .await;
        record_deletion(&app.db, a.id, doomed, author, now - 300).await;
        add_pending(&app.db, b.id, doomed, author, "B431 ag doomed", now - 200).await;
        let late = insert_item(
            &app.db,
            LIVE_STAGE_ID,
            author,
            "B431 ag late",
            "x",
            now - 1000,
        )
        .await;
        record_deletion(&app.db, a.id, late, author, now - 300).await;
        add_revision(&app.db, late, author, "B431 ag late", "Live", now - 100).await;
        let calm = insert_item(
            &app.db,
            LIVE_STAGE_ID,
            author,
            "B431 ag calm",
            "x",
            now - 1000,
        )
        .await;
        add_pending(&app.db, a.id, calm, author, "B431 ag calm", now - 500).await;

        let items = [new_item, modified, crossed, doomed, late, calm];
        let viewer = UserContext::administrator(Uuid::nil(), Vec::new());
        let status = app
            .stage()
            .item_stage_status(&items, &viewer)
            .await
            .expect("status");
        for stage in [a.id, b.id] {
            let review = app
                .stage()
                .review(stage, &viewer, &resolution_from(&[], false))
                .await
                .expect("review");
            let from_review = review_conflicts(&review);
            assert!(!from_review.is_empty(), "the seed makes conflicts");
            assert_eq!(
                status_conflicts(&status, &items, stage),
                from_review,
                "stage {stage}: the status call and the review disagree"
            );
        }

        // And each kind is the one expected, so agreement is not two empty
        // answers or two wrong ones.
        let codes_of = |item: Uuid| -> Vec<String> {
            status
                .of(item)
                .iter()
                .filter(|e| e.stage_id == a.id)
                .flat_map(|e| e.conflicts.iter().map(|c| format!("{c:?}")))
                .collect()
        };
        assert!(codes_of(new_item).is_empty());
        assert_eq!(codes_of(modified), vec!["LiveModified"]);
        assert_eq!(codes_of(crossed), vec!["CrossStage"]);
        assert_eq!(codes_of(doomed), vec!["CrossStage"]);
        assert_eq!(codes_of(late), vec!["LiveModified"]);
        assert!(codes_of(calm).is_empty());
        let deletion = status
            .of(doomed)
            .iter()
            .find(|e| e.stage_id == a.id)
            .unwrap();
        assert_eq!(deletion.key, format!("deletion:item:{doomed}"));
        assert_eq!(deletion.group_kind, "deletions");
        let revision = status.of(calm).iter().find(|e| e.stage_id == a.id).unwrap();
        assert_eq!(revision.key, format!("revision:{calm}"));
        assert_eq!(revision.group_kind, "items");
    });
}

// =============================================================================
// The stage a page or a save is really in
// =============================================================================

/// A link naming its stage shows that stage, whatever the session works
/// in, and the banner says the stage the page shows: a Live session
/// following a stage's link is told, a session in one stage following
/// another's link is told the other's name and offered its review, and a
/// link naming Live shows no banner.
#[test]
fn a_link_naming_its_stage_gets_that_stages_banner() {
    run_test(async {
        let app = shared_app().await;
        let spring = create_stage(&app.db, "b431lks").await;
        let autumn = create_stage(&app.db, "b431lka").await;
        let (author, _) = create_user(&app.db, "b431lk").await;
        let now = chrono::Utc::now().timestamp();
        let item = insert_item(
            &app.db,
            LIVE_STAGE_ID,
            author,
            "B431 linked page",
            "Words",
            now - 100,
        )
        .await;
        let banner = |label: &str| format!("You are previewing {label}. Visitors see Live.");
        let cookies = admin_session(app).await;

        let page = get_ok(app, &cookies, &format!("/item/{item}?stage={}", spring.id)).await;
        assert!(page.contains(&banner(&spring.label)), "{page}");

        switch_stage(app, &cookies, spring.id).await;
        let page = get_ok(app, &cookies, &format!("/item/{item}?stage={}", autumn.id)).await;
        assert!(page.contains(&banner(&autumn.label)), "{page}");
        assert!(!page.contains(&banner(&spring.label)), "{page}");
        assert!(
            page.contains(&format!("href=\"/admin/content/stages/{}\"", autumn.id)),
            "{page}"
        );

        let page = get_ok(
            app,
            &cookies,
            &format!("/item/{item}?stage={LIVE_STAGE_ID}"),
        )
        .await;
        assert!(!page.contains("You are previewing"), "{page}");
    });
}

/// The save message names the stage the save went to: an item that lives
/// in another stage saves there, so a save of it from a session in Spring
/// names the item's own stage, never Spring.
#[test]
fn a_save_of_another_stages_item_names_that_stage() {
    run_test(async {
        let app = shared_app().await;
        // Signed in first, so removed last: the stage's rows name this
        // editor until the stage's own cleanup removes them.
        let cookies = admin_session(app).await;
        let spring = create_stage(&app.db, "b431ows").await;
        let autumn = create_stage(&app.db, "b431owa").await;
        let (author, _) = create_user(&app.db, "b431ow").await;
        let now = chrono::Utc::now().timestamp();
        let item = insert_item(
            &app.db,
            autumn.id,
            author,
            "B431 autumn's own",
            "Original",
            now - 1000,
        )
        .await;
        switch_stage(app, &cookies, spring.id).await;

        let path = format!("/admin/content/{item}/edit");
        let (_, cookies, form) = get(app, &cookies, &path).await;
        let mut fields = hidden_fields(&form, "item_edit_page");
        fields.push(("title".to_string(), "B431 autumn's own, edited".to_string()));
        fields.push(("url_alias".to_string(), String::new()));
        fields.push(("op".to_string(), "Save".to_string()));
        let response = post_form(app, &cookies, &path, &fields).await;
        assert!(
            response.status().is_redirection(),
            "the save goes through: {}",
            response.status()
        );
        let stored: Uuid = sqlx::query_scalar("SELECT stage_id FROM item WHERE id = $1")
            .bind(item)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(stored, autumn.id, "the item stays in its own stage");
        let cookies = cookies_after(&cookies, &response);
        let landed = get_ok(app, &cookies, "/admin/people").await;
        assert!(
            landed.contains(&format!("Saved in {}.", autumn.label)),
            "{landed}"
        );
        assert!(
            !landed.contains(&format!("Saved in {}.", spring.label)),
            "{landed}"
        );
    });
}

/// The `<form>` whose action is `action`, as rendered.
fn form_with_action<'a>(html: &'a str, action: &str) -> &'a str {
    let needle = format!("action=\"{action}\"");
    let at = html
        .find(&needle)
        .unwrap_or_else(|| panic!("no form posts to {action}: {html}"));
    let start = html[..at].rfind("<form").expect("the form's start");
    let end = html[at..].find("</form>").map_or(html.len(), |e| e + at);
    &html[start..end]
}

/// Creating an item in a stage says so as a save does: the new item is in
/// the stage and not on Live until the stage is published.
#[test]
fn creating_an_item_in_a_stage_says_it_is_not_on_live() {
    run_test(async {
        let app = shared_app().await;
        let spring = create_stage(&app.db, "b431cr").await;
        let cookies = admin_session(app).await;
        let title = format!(
            "B431 created {}",
            &Uuid::now_v7().simple().to_string()[20..]
        );

        let (_, cookies, page) = get(app, &cookies, "/item/add/page").await;
        let form = form_with_action(&page, "/item/add/page");
        let mut fields: Vec<(String, String)> = inputs(form)
            .into_iter()
            .filter(|tag| attr(tag, "type") == Some("hidden"))
            .filter_map(|tag| {
                Some((
                    attr(tag, "name")?.to_string(),
                    attr(tag, "value").unwrap_or_default().to_string(),
                ))
            })
            .collect();
        fields.push(("title".to_string(), title.clone()));
        fields.push(("_stage".to_string(), spring.id.to_string()));
        let response = post_form(app, &cookies, "/item/add/page", &fields).await;
        assert!(
            response.status().is_redirection(),
            "the create goes through: {}",
            response.status()
        );
        let (created, stored): (Uuid, Uuid) =
            sqlx::query_as("SELECT id, stage_id FROM item WHERE title = $1")
                .bind(&title)
                .fetch_one(&app.db)
                .await
                .unwrap();
        let cleanup_pool = app.db.clone();
        common::defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM url_alias WHERE source = '/item/' || $1::text",
                "DELETE FROM item WHERE id = $1",
                "DELETE FROM item_revision WHERE item_id = $1",
            ] {
                sqlx::query(sql)
                    .bind(created)
                    .execute(&cleanup_pool)
                    .await
                    .ok();
            }
        });
        assert_eq!(stored, spring.id, "the item is created in the stage");
        let cookies = cookies_after(&cookies, &response);
        let landed = get_ok(app, &cookies, "/admin/people").await;
        assert!(
            landed.contains(&format!(
                "Saved in {}. Not on Live until the stage is published.",
                spring.label
            )),
            "{landed}"
        );
    });
}

/// The switch lands back on the very page it was posted from, its filters,
/// sort and page included.
#[test]
fn switching_keeps_the_lists_filters_sort_and_page() {
    run_test(async {
        let app = shared_app().await;
        let stage = create_stage(&app.db, "b431kq").await;
        let cookies = admin_session(app).await;
        let listed = "/admin/content?q=b431kq&sort=title&order=asc&page=2";

        let page = get_ok(app, &cookies, listed).await;
        let mut fields = hidden_fields(&page, SWITCH_FORM);
        fields.push(("stage_id".to_string(), stage.id.to_string()));
        let response = post_form(app, &cookies, SWITCH_ACTION, &fields).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(location(&response), listed);
    });
}

/// A stage's counts are offered only where its review would open: on a
/// site's own host the review is refused, so there are no counts to show
/// as an empty review; on the network host there are.
#[test]
fn a_refused_review_has_no_counts() {
    run_test(async {
        use trovato_kernel::tap::UserContext;
        use trovato_kernel::tenant_scope::{Scope, scope};
        let app = shared_app().await;
        let stage = create_stage(&app.db, "b431rc").await;
        let viewer = UserContext::administrator(Uuid::nil(), Vec::new());

        let here = app
            .stage()
            .stage_counts(stage.id, &viewer)
            .await
            .expect("counts");
        assert!(here.is_some(), "the network host reviews the stage");

        let on_site = scope(
            Scope {
                tenant: Uuid::now_v7(),
                network_host: false,
            },
            app.stage().stage_counts(stage.id, &viewer),
        )
        .await
        .expect("counts");
        assert_eq!(on_site, None, "a refused review is no empty review");

        let live = app
            .stage()
            .stage_counts(LIVE_STAGE_ID, &viewer)
            .await
            .expect("counts");
        assert_eq!(live, None);
    });
}
