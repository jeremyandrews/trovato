#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! The stage review and publish screens (B430), through real requests with a
//! real session and CSRF token: the stages list, the review page with its
//! decisions, the confirm step, publishing what was reviewed (and the stale
//! refusal), the result page, compare and discard.
//!
//! One seeded stage holds one of everything a review shows: a new item with
//! a staged alias and menu link, a pending revision of a Live item edited on
//! Live after it was staged (live modified), a pending revision of a Live
//! item another stage also has a revision of (cross stage), a staged alias
//! to an item on another stage (missing target), and a deletion of a Live
//! item with a Live alias and a Live menu link to it.
//!
//! Named to sort after every other kernel test target, so adding it does not
//! move any existing kernel target to a different CI shard.
//!
//! Requires Postgres and Redis; runs in CI.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, extract_cookies, run_test, shared_app};
use sqlx::PgPool;
use uuid::Uuid;

use trovato_kernel::models::stage::{CreateStage, LIVE_STAGE_ID, Stage};

// =============================================================================
// Requests
// =============================================================================

const BASE: &str = "/admin/content/stages";

/// The id of the review page's form, which posts to the confirm step.
const REVIEW_FORM: &str = "stage_review_form";
/// The id of the confirm page's form, which publishes.
const PUBLISH_FORM: &str = "stage_publish_form";
/// The id of the discard confirmation's form.
const DISCARD_FORM: &str = "stage_discard_form";

async fn body_text(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

/// The session's cookies after `response`: refreshed when it set any.
fn cookies_after(cookies: &str, response: &axum::response::Response) -> String {
    let refreshed = extract_cookies(response);
    if refreshed.is_empty() {
        cookies.to_string()
    } else {
        refreshed
    }
}

async fn get(app: &TestApp, cookies: &str, path: &str) -> (StatusCode, String, String) {
    let response = app
        .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let cookies = cookies_after(cookies, &response);
    // As a browser reads it: autoescape writes every `/` as `&#x2F;`.
    (status, cookies, html_unescape(&body_text(response).await))
}

async fn get_ok(app: &TestApp, cookies: &str, path: &str) -> (String, String) {
    let (status, cookies, body) = get(app, cookies, path).await;
    assert_eq!(status, StatusCode::OK, "GET {path} should render: {body}");
    (cookies, body)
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

/// Every `<input>` tag in `html`.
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

/// The fields a browser posts for the pipeline form `form_id` as rendered:
/// every hidden input, every checked radio and checkbox. Not the buttons.
fn posted_fields(html: &str, form_id: &str) -> Vec<(String, String)> {
    let form = common::form_in(html, form_id)
        .unwrap_or_else(|| panic!("the page must carry the form {form_id}: {html}"));
    inputs(form)
        .into_iter()
        .filter_map(|tag| {
            let kind = attr(tag, "type").unwrap_or("text");
            let name = attr(tag, "name")?;
            let value = attr(tag, "value").unwrap_or("on");
            let checked = tag.contains(" checked");
            match kind {
                "hidden" => Some((name.to_string(), value.to_string())),
                "radio" | "checkbox" if checked => Some((name.to_string(), value.to_string())),
                _ => None,
            }
        })
        .map(|(k, v)| (k, html_unescape(&v)))
        .collect()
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

/// `fields` with the value of radio group `name` set to `value`.
fn choose(mut fields: Vec<(String, String)>, name: &str, value: &str) -> Vec<(String, String)> {
    fields.retain(|(k, _)| k != name);
    fields.push((name.to_string(), value.to_string()));
    fields
}

/// The radio input of group `name` with `value`, as rendered.
fn radio<'a>(html: &'a str, name: &str, value: &str) -> &'a str {
    inputs(html)
        .into_iter()
        .find(|tag| attr(tag, "name") == Some(name) && attr(tag, "value") == Some(value))
        .unwrap_or_else(|| panic!("no radio {name}={value} on the page: {html}"))
}

/// The name of the decision radios of the conflict `conflict_key`.
fn decision(conflict_key: &str) -> String {
    format!("decision:{conflict_key}")
}

// =============================================================================
// The seeded stage
// =============================================================================

/// Everything the seed made, for assertions and cleanup.
#[derive(Clone)]
struct Seed {
    stage: Uuid,
    label: String,
    other: Uuid,
    author: Uuid,
    author_name: String,
    new_item: Uuid,
    new_alias: Uuid,
    new_alias_path: String,
    new_link: Uuid,
    live1: Uuid,
    live2: Uuid,
    other_item: Uuid,
    held_alias: Uuid,
    held_alias_path: String,
    doomed: Uuid,
    doomed_alias: Uuid,
    doomed_path: String,
    doomed_link: Uuid,
}

impl Seed {
    fn items(&self) -> Vec<Uuid> {
        vec![
            self.new_item,
            self.live1,
            self.live2,
            self.other_item,
            self.doomed,
        ]
    }

    fn review_path(&self) -> String {
        format!("{BASE}/{}", self.stage)
    }
}

async fn create_user(pool: &PgPool, prefix: &str) -> (Uuid, String) {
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
    (id, name)
}

/// An item row and its first revision, made by `author` at `at`.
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
    serde_json::json!({ "field_b430_note": body })
}

/// A new current revision of `item`, as an edit makes: `changed` moves too.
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
/// item's current revision then: the item row is not touched.
async fn add_pending(
    pool: &PgPool,
    stage: Uuid,
    item: Uuid,
    author: Uuid,
    title: &str,
    body: &str,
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
    .bind(body_fields(body))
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
    // Two items at one address on Live and a stage is a state no write makes
    // since an address is claimed (BG15x), but an upgraded site can hold it:
    // the upgrade keeps both rows and leaves the claim with the first holder.
    // The row is inserted so, the claim kept by whoever held it before.
    let mut tx = pool.begin().await.expect("begin");
    let held: Vec<(Uuid, String, String, String, Uuid, Option<Uuid>)> = sqlx::query_as(
        "DELETE FROM item_unique WHERE item_type = '*' AND field = 'alias:en' \
         AND value_key = 'v:' || $1 \
         RETURNING tenant_id, item_type, field, value_key, item_id, stage_id",
    )
    .bind(alias)
    .fetch_all(&mut *tx)
    .await
    .expect("set the claim aside");
    sqlx::query(
        "INSERT INTO url_alias (id, source, alias, language, stage_id, created) VALUES ($1, $2, $3, 'en', $4, $5)",
    )
    .bind(id)
    .bind(source)
    .bind(alias)
    .bind(stage)
    .bind(chrono::Utc::now().timestamp())
    .execute(&mut *tx)
    .await
    .expect("create alias");
    for (tenant, item_type, field, key, item, claim_stage) in held {
        sqlx::query(
            "DELETE FROM item_unique WHERE tenant_id = $1 AND item_type = $2 AND field = $3 \
             AND value_key = $4",
        )
        .bind(tenant)
        .bind(&item_type)
        .bind(&field)
        .bind(&key)
        .execute(&mut *tx)
        .await
        .expect("drop the new claim");
        sqlx::query(
            "INSERT INTO item_unique (tenant_id, item_type, field, value_key, item_id, stage_id) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(tenant)
        .bind(&item_type)
        .bind(&field)
        .bind(&key)
        .bind(item)
        .bind(claim_stage)
        .execute(&mut *tx)
        .await
        .expect("put the first holder's claim back");
    }
    tx.commit().await.expect("commit");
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

/// A stage, removed with its deletion records and publish records when the
/// test ends.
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
            "DELETE FROM stage_publish WHERE stage_id = $1",
            "DELETE FROM stage_deletion WHERE stage_id = $1",
            "DELETE FROM stage_item_revision WHERE stage_id = $1",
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

/// Seed the stage described in the file header into `pool`.
async fn seed(pool: &PgPool, prefix: &str) -> Seed {
    // The other stage is created first so its cleanup runs last: the
    // stage's cleanups (registered later) run before it.
    let other = create_stage(pool, &format!("{prefix}_b")).await;
    let stage = create_stage(pool, &format!("{prefix}_a")).await;
    let (author, author_name) = create_user(pool, "b430anna").await;
    let now = chrono::Utc::now().timestamp();
    let tag = Uuid::now_v7().simple().to_string();

    // A new item, with a staged alias and menu link.
    let new_item = insert_item(
        pool,
        stage.id,
        author,
        "B430 new page",
        "Brand new words",
        now - 500,
    )
    .await;
    let new_alias_path = format!("/b430-new-{tag}");
    let new_alias = insert_alias(
        pool,
        stage.id,
        &format!("/item/{new_item}"),
        &new_alias_path,
    )
    .await;
    let new_link = insert_link(
        pool,
        stage.id,
        &format!("/item/{new_item}"),
        "B430 new link",
    )
    .await;

    // Live modified: staged at now - 500, edited on Live at now - 100.
    let live1 = insert_item(
        pool,
        LIVE_STAGE_ID,
        author,
        "B430 live one",
        "Original words",
        now - 1000,
    )
    .await;
    add_pending(
        pool,
        stage.id,
        live1,
        author,
        "B430 live one",
        "Staged words",
        now - 500,
    )
    .await;
    add_revision(
        pool,
        live1,
        author,
        "B430 live one",
        "Live words",
        now - 100,
    )
    .await;

    // Cross stage: another stage has a revision of the same item.
    let live2 = insert_item(
        pool,
        LIVE_STAGE_ID,
        author,
        "B430 live two",
        "Two words",
        now - 1000,
    )
    .await;
    add_pending(
        pool,
        stage.id,
        live2,
        author,
        "B430 live two",
        "Two staged words",
        now - 500,
    )
    .await;
    add_pending(
        pool,
        other.id,
        live2,
        author,
        "B430 live two",
        "Two words elsewhere",
        now - 500,
    )
    .await;

    // Missing target: a staged alias to an item on the other stage.
    let other_item = insert_item(
        pool,
        other.id,
        author,
        "B430 elsewhere",
        "Elsewhere",
        now - 500,
    )
    .await;
    let held_alias_path = format!("/b430-held-{tag}");
    let held_alias = insert_alias(
        pool,
        stage.id,
        &format!("/item/{other_item}"),
        &held_alias_path,
    )
    .await;

    // A deletion of a Live item that has a Live alias and menu link.
    let doomed = insert_item(
        pool,
        LIVE_STAGE_ID,
        author,
        "B430 doomed",
        "Doomed words",
        now - 1000,
    )
    .await;
    let doomed_path = format!("/b430-doomed-{tag}");
    let doomed_alias = insert_alias(
        pool,
        LIVE_STAGE_ID,
        &format!("/item/{doomed}"),
        &doomed_path,
    )
    .await;
    let doomed_link = insert_link(pool, LIVE_STAGE_ID, &doomed_path, "B430 doomed link").await;
    sqlx::query(
        "INSERT INTO stage_deletion (stage_id, entity_type, entity_id, deleted_at, deleted_by) \
         VALUES ($1, 'item', $2, $3, $4)",
    )
    .bind(stage.id)
    .bind(doomed.to_string())
    .bind(now - 50)
    .bind(author)
    .execute(pool)
    .await
    .expect("record the deletion");

    Seed {
        stage: stage.id,
        label: stage.label,
        other: other.id,
        author,
        author_name,
        new_item,
        new_alias,
        new_alias_path,
        new_link,
        live1,
        live2,
        other_item,
        held_alias,
        held_alias_path,
        doomed,
        doomed_alias,
        doomed_path,
        doomed_link,
    }
}

/// Every row the seed made, as text, so "writes nothing" is one comparison.
async fn rows_of(pool: &PgPool, seed: &Seed) -> String {
    let items: Vec<(Uuid, Uuid, i64, Option<Uuid>, String)> = sqlx::query_as(
        "SELECT id, stage_id, changed, current_revision_id, title FROM item WHERE id = ANY($1) ORDER BY id",
    )
    .bind(seed.items())
    .fetch_all(pool)
    .await
    .unwrap();
    let aliases: Vec<(Uuid, Uuid, String)> =
        sqlx::query_as("SELECT id, stage_id, alias FROM url_alias WHERE id = ANY($1) ORDER BY id")
            .bind(vec![seed.new_alias, seed.held_alias, seed.doomed_alias])
            .fetch_all(pool)
            .await
            .unwrap();
    let links: Vec<(Uuid, Uuid, String)> = sqlx::query_as(common::menu_links::sql(
        "SELECT id, stage_id, path FROM {links} l WHERE id = ANY($1) ORDER BY id",
    ))
    .bind(vec![seed.new_link, seed.doomed_link])
    .fetch_all(pool)
    .await
    .unwrap();
    let deletions: Vec<(String, String)> = sqlx::query_as(
        "SELECT entity_type, entity_id FROM stage_deletion WHERE stage_id = $1 ORDER BY 1, 2",
    )
    .bind(seed.stage)
    .fetch_all(pool)
    .await
    .unwrap();
    let pending: Vec<(Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT stage_id, item_id, revision_id FROM stage_item_revision \
         WHERE stage_id = ANY($1) ORDER BY 1, 2",
    )
    .bind(vec![seed.stage, seed.other])
    .fetch_all(pool)
    .await
    .unwrap();
    let publishes: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM stage_publish WHERE stage_id = $1")
            .bind(seed.stage)
            .fetch_one(pool)
            .await
            .unwrap();
    format!("{items:?}\n{aliases:?}\n{links:?}\n{deletions:?}\n{pending:?}\npublishes {publishes}")
}

/// A signed-in administrator, removed when the test ends.
async fn admin_session(app: &TestApp) -> String {
    let name = format!("b430adm_{}", Uuid::now_v7().simple());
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

/// The review page, then the confirm page reached from it with `choices`
/// (conflict key, `skip` or `overwrite`). Returns the cookies and the
/// confirm page.
async fn confirm_with(
    app: &TestApp,
    cookies: &str,
    seed: &Seed,
    choices: &[(String, &str)],
) -> (String, String) {
    let (cookies, review) = get_ok(app, cookies, &seed.review_path()).await;
    let mut fields = posted_fields(&review, REVIEW_FORM);
    for (key, value) in choices {
        fields = choose(fields, &decision(key), value);
    }
    let response = post_form(
        app,
        &cookies,
        &format!("{}/confirm", seed.review_path()),
        &fields,
    )
    .await;
    let status = response.status();
    let cookies = cookies_after(&cookies, &response);
    let body = html_unescape(&body_text(response).await);
    assert_eq!(status, StatusCode::OK, "the confirm page renders: {body}");
    (cookies, body)
}

// =============================================================================
// Access
// =============================================================================

/// Every screen is refused without `publish stages`.
#[test]
fn every_screen_is_refused_without_publish_stages() {
    run_test(async {
        let app = shared_app().await;
        let seed = seed(&app.db, "b430ac").await;
        let name = format!("b430plain_{}", Uuid::now_v7().simple());
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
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
        let cookies = app.login(&name, "test-password-123").await;
        for path in [
            BASE.to_string(),
            seed.review_path(),
            format!("{}/compare/revision:{}", seed.review_path(), seed.live1),
            format!("{}/discard/item:{}", seed.review_path(), seed.new_item),
            format!("{}/publishes/{}", seed.review_path(), Uuid::now_v7()),
            format!(
                "{}/publishes/{}/compare/{}",
                seed.review_path(),
                Uuid::now_v7(),
                seed.live1
            ),
        ] {
            let (status, _, _) = get(app, &cookies, &path).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "GET {path}");
        }
        for path in [
            format!("{}/confirm", seed.review_path()),
            format!("{}/publish", seed.review_path()),
            format!("{}/discard/item:{}", seed.review_path(), seed.new_item),
        ] {
            let response = post_form(app, &cookies, &path, &[]).await;
            assert_eq!(response.status(), StatusCode::FORBIDDEN, "POST {path}");
        }
    });
}

// =============================================================================
// The stages list
// =============================================================================

/// The list has a row per stage with its changes, its conflicts in words
/// and a link to review it.
#[test]
fn the_stages_list_counts_changes_and_conflicts_and_links_the_review() {
    run_test(async {
        let app = shared_app().await;
        let seed = seed(&app.db, "b430ls").await;
        let cookies = admin_session(app).await;
        let (_, html) = get_ok(app, &cookies, BASE).await;
        assert!(html.contains(&seed.label), "{html}");
        assert!(
            html.contains(&format!("href=\"{}\"", seed.review_path())),
            "a Review and publish link to the stage: {html}"
        );
        assert!(html.contains("Review and publish"), "{html}");
        assert!(html.contains("3 need a decision"), "{html}");
        assert!(
            html.contains("/admin/structure/stages"),
            "links to where stages are created and edited: {html}"
        );
    });
}

// =============================================================================
// The review page
// =============================================================================

/// The review page lists every change kind of the seeded stage, each
/// conflict in a fieldset with Skip checked, what is held back, and posts to
/// the confirm step.
#[test]
fn the_review_page_lists_every_change_and_each_conflict_with_skip_preselected() {
    run_test(async {
        let app = shared_app().await;
        let seed = seed(&app.db, "b430rv").await;
        let cookies = admin_session(app).await;
        let before = rows_of(&app.db, &seed).await;
        let (_, html) = get_ok(app, &cookies, &seed.review_path()).await;
        assert_eq!(
            rows_of(&app.db, &seed).await,
            before,
            "a review writes nothing"
        );

        assert!(html.contains(&seed.label), "the heading names the stage");
        for section in ["Needs a decision", "Held back", "Will publish"] {
            assert!(html.contains(section), "{section}: {html}");
        }
        for group in ["Items", "URL aliases", "Menu links", "Deletions"] {
            assert!(html.contains(group), "the {group} group: {html}");
        }
        // Needs a decision comes first.
        let decide = html.find("Needs a decision").unwrap();
        assert!(decide < html.find("Held back").unwrap());
        assert!(decide < html.find("Will publish").unwrap());

        // Every entry, its change in words, who staged it.
        for label in [
            "B430 new page",
            "B430 live one",
            "B430 live two",
            "B430 doomed",
            seed.new_alias_path.as_str(),
            seed.held_alias_path.as_str(),
            "B430 new link",
        ] {
            assert!(html.contains(label), "{label} on the review: {html}");
        }
        for change in ["New", "Changed", "Deleted"] {
            assert!(html.contains(change), "{change}: {html}");
        }
        assert!(html.contains(&seed.author_name), "who staged it");
        // What the deletion takes with it.
        assert!(html.contains(&seed.doomed_path), "{html}");
        assert!(html.contains("B430 doomed link"), "{html}");

        // Each conflict kind, Skip checked and Overwrite not.
        let form = common::form_in(&html, REVIEW_FORM).expect("the review form");
        for key in [
            format!("item:{}", seed.live1),
            format!("item:{}", seed.live2),
            format!("url_alias:{}", seed.held_alias_path),
        ] {
            let name = decision(&key);
            assert!(
                radio(form, &name, "skip").contains(" checked"),
                "Skip is checked for {key}"
            );
            assert!(
                !radio(form, &name, "overwrite").contains(" checked"),
                "Overwrite is not checked for {key}"
            );
        }
        assert!(form.contains("<fieldset"), "decisions are fieldsets");
        assert!(form.contains("<legend"), "with legends");
        assert!(form.contains("Skip: keep Live as it is"), "{form}");
        assert!(form.contains("Overwrite:"), "{form}");
        assert!(form.contains("Continue"), "{form}");
        assert!(
            html.contains(&format!(
                "{}/compare/revision:{}",
                seed.review_path(),
                seed.live1
            )),
            "a conflict links its compare: {html}"
        );
        assert!(
            html.contains(&format!(
                "{}/discard/item:{}",
                seed.review_path(),
                seed.new_item
            )),
            "an entry links its discard: {html}"
        );
    });
}

/// A stage with nothing on it says so and offers no button.
#[test]
fn an_empty_stage_has_nothing_to_publish_and_no_button() {
    run_test(async {
        let app = shared_app().await;
        let stage = create_stage(&app.db, "b430em").await;
        let cookies = admin_session(app).await;
        let (_, html) = get_ok(app, &cookies, &format!("{BASE}/{}", stage.id)).await;
        assert!(html.contains("Nothing to publish"), "{html}");
        assert!(common::form_in(&html, REVIEW_FORM).is_none(), "{html}");
        assert!(!html.contains("Continue"), "{html}");
    });
}

// =============================================================================
// Confirm, publish, result
// =============================================================================

/// The confirm page lists each chosen Overwrite with what it loses, the
/// counts, and carries the choices to the publish.
#[test]
fn the_confirm_page_lists_each_overwrite_and_the_counts() {
    run_test(async {
        let app = shared_app().await;
        let seed = seed(&app.db, "b430cf").await;
        let cookies = admin_session(app).await;
        let before = rows_of(&app.db, &seed).await;
        let overwrite = format!("item:{}", seed.live1);
        let (_, html) =
            confirm_with(app, &cookies, &seed, &[(overwrite.clone(), "overwrite")]).await;
        assert_eq!(
            rows_of(&app.db, &seed).await,
            before,
            "confirm writes nothing"
        );

        assert!(
            html.contains(&format!("Publish {} to Live?", seed.label)),
            "{html}"
        );
        assert!(
            html.contains("B430 live one"),
            "the Overwrite is listed: {html}"
        );
        assert!(
            html.contains(&seed.author_name),
            "with what it loses (the Live edit and who made it): {html}"
        );
        assert!(html.contains("1 conflict will be overwritten"), "{html}");
        assert!(html.contains("2 conflicts are skipped"), "{html}");
        assert!(html.contains("held back"), "{html}");
        assert!(
            !html.contains("Delete this stage after publishing"),
            "not offered while something is skipped or held back: {html}"
        );
        let form = common::form_in(&html, PUBLISH_FORM).expect("the publish form");
        let fields = posted_fields(&html, PUBLISH_FORM);
        assert!(
            fields.contains(&("overwrite".to_string(), overwrite.clone())),
            "{fields:?}"
        );
        assert!(fields.iter().any(|(k, _)| k == "fingerprint"), "{fields:?}");
        assert!(form.contains("Publish to Live"), "{form}");
        assert!(
            html.contains(&format!(
                "href=\"{}?overwrite={}\"",
                seed.review_path(),
                overwrite.replace(':', "%3A")
            )),
            "Back to review keeps the choices: {html}"
        );
        assert!(html.contains("Back to review"), "{html}");
    });
}

/// A Live edit after the review sends the publish back to the review with a
/// notice and the choices kept, and writes nothing.
#[test]
fn a_publish_after_a_live_edit_returns_to_the_review_and_writes_nothing() {
    run_test(async {
        let app = shared_app().await;
        let seed = seed(&app.db, "b430st").await;
        let cookies = admin_session(app).await;
        let overwrite = format!("item:{}", seed.live2);
        let (cookies, html) =
            confirm_with(app, &cookies, &seed, &[(overwrite.clone(), "overwrite")]).await;
        let fields = posted_fields(&html, PUBLISH_FORM);

        // Live changes after the review.
        add_revision(
            &app.db,
            seed.doomed,
            seed.author,
            "B430 doomed",
            "Edited on Live meanwhile",
            chrono::Utc::now().timestamp() + 5,
        )
        .await;
        let before = rows_of(&app.db, &seed).await;

        let response = post_form(
            app,
            &cookies,
            &format!("{}/publish", seed.review_path()),
            &fields,
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let to = location(&response);
        assert!(
            to.starts_with(&seed.review_path()) && to.contains("overwrite="),
            "back to the review with the choices kept: {to}"
        );
        let cookies = cookies_after(&cookies, &response);
        assert_eq!(rows_of(&app.db, &seed).await, before, "nothing was written");

        let (_, review) = get_ok(app, &cookies, &to).await;
        assert!(
            review.contains(
                "This stage changed since you reviewed it. Check it again before publishing."
            ),
            "{review}"
        );
        let form = common::form_in(&review, REVIEW_FORM).expect("the review form");
        assert!(
            radio(form, &decision(&overwrite), "overwrite").contains(" checked"),
            "the Overwrite chosen is kept"
        );
    });
}

/// A publish lands on its result page, which says what was published,
/// skipped and held back and links each changed Live item.
#[test]
fn a_successful_publish_lands_on_its_result_page() {
    run_test(async {
        let app = shared_app().await;
        let seed = seed(&app.db, "b430pb").await;
        let cookies = admin_session(app).await;
        let (cookies, html) = confirm_with(app, &cookies, &seed, &[]).await;
        let fields = posted_fields(&html, PUBLISH_FORM);
        let response = post_form(
            app,
            &cookies,
            &format!("{}/publish", seed.review_path()),
            &fields,
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let to = location(&response);
        let prefix = format!("{}/publishes/", seed.review_path());
        assert!(to.starts_with(&prefix), "the result page: {to}");
        let publish_id = Uuid::parse_str(&to[prefix.len()..]).expect("a publish id");
        let recorded: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM stage_publish WHERE id = $1 AND stage_id = $2",
        )
        .bind(publish_id)
        .bind(seed.stage)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(recorded, 1);
        let new_stage: Uuid = sqlx::query_scalar("SELECT stage_id FROM item WHERE id = $1")
            .bind(seed.new_item)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(new_stage, LIVE_STAGE_ID, "the new item is on Live");

        let cookies = cookies_after(&cookies, &response);
        let (_, result) = get_ok(app, &cookies, &to).await;
        assert!(result.contains("B430 new page"), "published: {result}");
        assert!(
            result.contains(&format!(
                "href=\"/item/{}?stage={LIVE_STAGE_ID}\"",
                seed.new_item
            )),
            "links the changed item as Live shows it: {result}"
        );
        assert!(result.contains("B430 doomed"), "deleted: {result}");
        assert!(result.contains("Skipped"), "{result}");
        assert!(result.contains("Held back"), "{result}");
        assert!(result.contains("B430 live one"), "skipped: {result}");

        // The review lists it among the recent publishes.
        let (_, review) = get_ok(app, &cookies, &seed.review_path()).await;
        assert!(review.contains(&to), "{review}");
    });
}

// =============================================================================
// Compare and discard
// =============================================================================

/// Compare shows the Live and staged differences of a changed item, the
/// staged fields of a new one, and the Live fields a deletion removes.
#[test]
fn compare_shows_live_and_staged_differences() {
    run_test(async {
        let app = shared_app().await;
        let seed = seed(&app.db, "b430cm").await;
        let cookies = admin_session(app).await;
        let (_, html) = get_ok(
            app,
            &cookies,
            &format!("{}/compare/revision:{}", seed.review_path(), seed.live1),
        )
        .await;
        assert!(html.contains("B430 live one"), "{html}");
        assert!(html.contains("Live"), "Live is named: {html}");
        assert!(html.contains("Staged"), "the staged value: {html}");
        assert!(html.contains("words"), "{html}");
        assert!(
            html.contains("<del class=\"diff-removed\">Live</del>"),
            "the Live value removed: {html}"
        );
        assert!(
            html.contains("<ins class=\"diff-added\">Staged</ins>"),
            "the staged value added: {html}"
        );

        let (_, new) = get_ok(
            app,
            &cookies,
            &format!("{}/compare/item:{}", seed.review_path(), seed.new_item),
        )
        .await;
        assert!(new.contains("Not on Live yet"), "{new}");
        assert!(new.contains("Brand new words"), "the staged fields: {new}");

        let (_, gone) = get_ok(
            app,
            &cookies,
            &format!(
                "{}/compare/deletion:item:{}",
                seed.review_path(),
                seed.doomed
            ),
        )
        .await;
        assert!(
            gone.contains("Doomed words"),
            "the Live fields that go: {gone}"
        );

        let (status, _, _) = get(
            app,
            &cookies,
            &format!("{}/compare/item:{}", seed.review_path(), Uuid::now_v7()),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "an entry the stage lacks");
    });
}

/// Discard confirms with what goes with the entry, removes it, says so, and
/// leaves Live as it was.
#[test]
fn discard_removes_one_entry_after_its_confirm() {
    run_test(async {
        let app = shared_app().await;
        let seed = seed(&app.db, "b430dc").await;
        let cookies = admin_session(app).await;
        let path = format!("{}/discard/item:{}", seed.review_path(), seed.new_item);
        let (cookies, html) = get_ok(app, &cookies, &path).await;
        assert!(html.contains("B430 new page"), "{html}");
        assert!(
            html.contains(&seed.new_alias_path),
            "the staged alias goes with it: {html}"
        );
        assert!(
            html.contains("B430 new link"),
            "the staged menu link goes with it: {html}"
        );
        let item_stage: Option<Uuid> =
            sqlx::query_scalar("SELECT stage_id FROM item WHERE id = $1")
                .bind(seed.new_item)
                .fetch_optional(&app.db)
                .await
                .unwrap();
        assert_eq!(item_stage, Some(seed.stage), "the confirm removes nothing");

        let fields = posted_fields(&html, DISCARD_FORM);
        let response = post_form(app, &cookies, &path, &fields).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(location(&response), seed.review_path());
        let cookies = cookies_after(&cookies, &response);
        let gone: Option<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE id = $1")
            .bind(seed.new_item)
            .fetch_optional(&app.db)
            .await
            .unwrap();
        assert_eq!(gone, None, "the staged item is gone");
        let live_alias: Option<Uuid> =
            sqlx::query_scalar("SELECT stage_id FROM url_alias WHERE id = $1")
                .bind(seed.doomed_alias)
                .fetch_optional(&app.db)
                .await
                .unwrap();
        assert_eq!(live_alias, Some(LIVE_STAGE_ID), "Live is untouched");

        let (_, review) = get_ok(app, &cookies, &seed.review_path()).await;
        assert!(
            review.contains(&format!(
                "Removed from {}. Live was not changed.",
                seed.label
            )),
            "{review}"
        );
        assert!(!review.contains("B430 new page"), "{review}");
    });
}

// =============================================================================
// The service the screens read
// =============================================================================

/// The groups come in the kinds' order, every entry by a key of its own;
/// each conflict is a decision with Skip chosen and its entry found; what is
/// held back says what it waits on; confirm refuses a stale fingerprint and
/// answers the chosen plan; compare reads Live's and the stage's revision;
/// and a publish records the groups its result page lists.
#[test]
fn the_service_presents_groups_decisions_confirm_compare_and_records_groups() {
    run_test(async {
        use trovato_kernel::stage::review::{EntryOutcome, StaleReview, resolution_from};
        use trovato_kernel::tap::UserContext;

        let app = shared_app().await;
        let seed = seed(&app.db, "b430sv").await;
        let operator = UserContext::administrator(Uuid::nil(), Vec::new());
        let skip = resolution_from(&[], false);
        let review = app
            .stage()
            .review(seed.stage, &operator, &skip)
            .await
            .expect("review");

        let groups = review.groups();
        let headings: Vec<&str> = groups.iter().map(|g| g.heading.as_str()).collect();
        assert_eq!(
            headings,
            ["Items", "URL aliases", "Menu links", "Deletions"]
        );
        let mut keys: Vec<&str> = groups
            .iter()
            .flat_map(|g| g.entries.iter().map(|e| e.key.as_str()))
            .collect();
        let count = keys.len();
        keys.sort_unstable();
        keys.dedup();
        assert_eq!(keys.len(), count, "every entry has a key of its own");
        assert_eq!(count, 7, "{keys:?}");

        let decisions = review.decisions(&groups);
        assert_eq!(decisions.len(), 3, "{decisions:#?}");
        assert!(decisions.iter().all(|d| !d.overwrite));
        let live1 = decisions
            .iter()
            .find(|d| d.conflict_key == format!("item:{}", seed.live1))
            .expect("the live modified decision");
        assert_eq!(
            live1.entry.as_ref().map(|e| e.key.clone()),
            Some(format!("revision:{}", seed.live1))
        );
        assert!(
            live1.sentence.contains(&seed.author_name),
            "{}",
            live1.sentence
        );

        let held = review.held(&groups, &decisions);
        let alias = held
            .iter()
            .find(|h| h.entry.key == format!("url_alias:{}", seed.held_alias))
            .expect("the held alias");
        assert_eq!(
            alias.waits_on.as_ref().map(|(_, href)| href.clone()),
            Some(format!("/item/{}", seed.other_item)),
            "a missing target waits on the path it points at"
        );
        let revision = held
            .iter()
            .find(|h| h.entry.key == format!("revision:{}", seed.live1))
            .expect("the skipped revision");
        assert_eq!(
            revision.waits_on.as_ref().map(|(_, href)| href.clone()),
            Some(format!("#{}", live1.anchor)),
            "a skipped entry waits on its decision"
        );
        assert!(
            held.iter()
                .all(|h| h.entry.outcome == EntryOutcome::HeldBack)
        );

        // Confirm.
        let overwrite = resolution_from(&[format!("item:{}", seed.live2)], false);
        let stale = app
            .stage()
            .confirm(
                seed.stage,
                &operator,
                &skip,
                "not the fingerprint",
                &overwrite,
            )
            .await
            .expect_err("a fingerprint that is not the review's is stale");
        assert!(stale.downcast_ref::<StaleReview>().is_some(), "{stale:#}");
        let chosen = app
            .stage()
            .confirm(
                seed.stage,
                &operator,
                &skip,
                &review.fingerprint,
                &overwrite,
            )
            .await
            .expect("confirm");
        assert_eq!(chosen.overwrites(), vec![format!("item:{}", seed.live2)]);
        assert_ne!(chosen.fingerprint, review.fingerprint);

        // Compare.
        let compared = app
            .stage()
            .compare(
                seed.stage,
                &format!("revision:{}", seed.live1),
                &operator,
                app.state.items(),
                app.state.content_types(),
            )
            .await
            .expect("compare");
        assert!(compared.live.is_some() && compared.staged.is_some());
        assert_eq!(compared.comparison.fields.len(), 1, "{compared:#?}");

        // A publish records its groups.
        let outcome = app
            .stage()
            .publish_reviewed(seed.stage, &operator, &overwrite, &chosen.fingerprint)
            .await
            .expect("publish");
        let record = app
            .stage()
            .publish_record(outcome.publish_id.expect("a record"))
            .await
            .expect("load the record")
            .expect("the record");
        let recorded: Vec<&str> = record.groups.iter().map(|g| g.heading.as_str()).collect();
        assert_eq!(
            recorded,
            ["Items", "URL aliases", "Menu links", "Deletions"]
        );
        let published = record
            .groups
            .iter()
            .flat_map(|g| g.entries.iter())
            .find(|e| e.key == format!("revision:{}", seed.live2))
            .expect("the overwritten revision");
        assert_eq!(published.outcome, EntryOutcome::Publishes);
    });
}

// =============================================================================
// What each link and step shows, exactly
// =============================================================================

/// The CSRF token of `cookies`'s session, from a page's meta tag.
async fn csrf(app: &TestApp, cookies: &str) -> String {
    let (_, _, html) = get(app, cookies, "/user/profile").await;
    let pos = html.find("csrf-token").expect("csrf-token meta tag");
    let start = html[pos..].find("content=\"").map(|p| pos + p + 9).unwrap();
    let end = html[start..].find('"').map(|p| start + p).unwrap();
    html[start..end].to_string()
}

/// Make `stage` the session's stage, as the toolbar's switcher does.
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

/// A pending revision another stage also changes, of an item Live changed
/// since: two conflicts on one key are one decision, one radio group.
#[test]
fn two_conflicts_on_one_item_are_one_decision_on_the_page() {
    run_test(async {
        let app = shared_app().await;
        let seed = seed(&app.db, "b430tw").await;
        let now = chrono::Utc::now().timestamp();
        add_revision(
            &app.db,
            seed.live2,
            seed.author,
            "B430 live two",
            "Two words on Live",
            now - 10,
        )
        .await;
        let cookies = admin_session(app).await;
        let (_, html) = get_ok(app, &cookies, &seed.review_path()).await;
        let key = format!("item:{}", seed.live2);
        let name = format!("name=\"{}\"", decision(&key));
        assert_eq!(
            html.matches(&name).count(),
            2,
            "one Skip and one Overwrite for the item: {html}"
        );
        let mut ids: Vec<&str> = inputs(&html)
            .into_iter()
            .filter_map(|tag| attr(tag, "id"))
            .collect();
        let count = ids.len();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), count, "every control id is its own: {html}");
        assert!(html.contains("also changes it."), "{html}");
        assert!(html.contains("on Live after it was staged."), "{html}");
    });
}

/// An overwrite of a Live edit made after the stage's revision: the result
/// compares Live before the publish (the Live edit) with Live after (the
/// staged revision, older though it is).
#[test]
fn the_result_compares_live_before_the_publish_with_after() {
    run_test(async {
        let app = shared_app().await;
        let seed = seed(&app.db, "b430rc").await;
        let cookies = admin_session(app).await;
        let overwrite = format!("item:{}", seed.live1);
        let (cookies, html) =
            confirm_with(app, &cookies, &seed, &[(overwrite.clone(), "overwrite")]).await;
        let fields = posted_fields(&html, PUBLISH_FORM);
        let response = post_form(
            app,
            &cookies,
            &format!("{}/publish", seed.review_path()),
            &fields,
        )
        .await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        let to = location(&response);
        let cookies = cookies_after(&cookies, &response);
        let (cookies, result) = get_ok(app, &cookies, &to).await;
        let compare = format!("{to}/compare/{}", seed.live1);
        assert!(
            result.contains(&format!("href=\"{compare}\"")),
            "the overwritten item's comparison: {result}"
        );
        let (_, compared) = get_ok(app, &cookies, &compare).await;
        assert!(
            compared.contains("<del class=\"diff-removed\">Live</del>"),
            "the Live edit went: {compared}"
        );
        assert!(
            compared.contains("<ins class=\"diff-added\">Staged</ins>"),
            "the staged revision came: {compared}"
        );

        // An item the publish did not change on Live has no comparison.
        let (status, _, _) = get(app, &cookies, &format!("{to}/compare/{}", seed.new_item)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    });
}

/// "View on Live" shows Live and "View on the stage" the stage's revision,
/// whatever stage the session reads.
#[test]
fn item_links_show_the_version_they_name() {
    run_test(async {
        let app = shared_app().await;
        let stage = create_stage(&app.db, "b430vl").await;
        let (author, _) = create_user(&app.db, "b430vl").await;
        let now = chrono::Utc::now().timestamp();
        let item = insert_item(
            &app.db,
            LIVE_STAGE_ID,
            author,
            "B430 shown on Live",
            "Live",
            now - 100,
        )
        .await;
        add_pending(
            &app.db,
            stage.id,
            item,
            author,
            "B430 shown on the stage",
            "Staged",
            now - 50,
        )
        .await;
        let cookies = admin_session(app).await;
        let (cookies, review) = get_ok(app, &cookies, &format!("{BASE}/{}", stage.id)).await;
        let live_url = format!("/item/{item}?stage={LIVE_STAGE_ID}");
        let stage_url = format!("/item/{item}?stage={}", stage.id);
        assert!(review.contains(&format!("href=\"{live_url}\"")), "{review}");
        assert!(
            review.contains(&format!("href=\"{stage_url}\"")),
            "{review}"
        );

        // On the stage, Live's link still shows Live.
        switch_stage(app, &cookies, stage.id).await;
        let (_, on_live) = get_ok(app, &cookies, &live_url).await;
        assert!(on_live.contains("B430 shown on Live"), "{on_live}");
        assert!(!on_live.contains("B430 shown on the stage"), "{on_live}");

        // On Live, the stage's link shows the stage.
        switch_stage(app, &cookies, LIVE_STAGE_ID).await;
        let (_, on_stage) = get_ok(app, &cookies, &stage_url).await;
        assert!(on_stage.contains("B430 shown on the stage"), "{on_stage}");
    });
}

/// A staged alias is compared with the Live alias of its own path,
/// language and site, not another language's, and not only the aliases a
/// deletion takes.
#[test]
fn an_alias_compares_with_the_live_alias_of_its_path_and_language() {
    run_test(async {
        use trovato_kernel::stage::review::resolution_from;
        use trovato_kernel::tap::UserContext;

        let app = shared_app().await;
        let stage = create_stage(&app.db, "b430al").await;
        let (author, _) = create_user(&app.db, "b430al").await;
        let now = chrono::Utc::now().timestamp();
        let path = format!("/b430-alias-{}", Uuid::now_v7().simple());
        let other_language =
            insert_item(&app.db, LIVE_STAGE_ID, author, "B430 de", "de", now).await;
        let before = insert_item(&app.db, LIVE_STAGE_ID, author, "B430 before", "b", now).await;
        let after = insert_item(&app.db, LIVE_STAGE_ID, author, "B430 after", "a", now).await;
        // A language of this test's own (the row only: the site's language
        // list is not reloaded), removed after the alias in it (cleanups run
        // last registered first).
        let language = format!("x{}", &Uuid::now_v7().simple().to_string()[21..]);
        sqlx::query(
            "INSERT INTO language (id, label, weight, is_default, direction) \
             VALUES ($1, 'B430 other', 99, false, 'ltr')",
        )
        .bind(&language)
        .execute(&app.db)
        .await
        .expect("insert language");
        let pool = app.db.clone();
        let cleanup_language = language.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM language WHERE id = $1")
                .bind(cleanup_language)
                .execute(&pool)
                .await
                .ok();
        });
        // Made first, so a match on the path alone would find it first.
        let other = insert_alias(
            &app.db,
            LIVE_STAGE_ID,
            &format!("/item/{other_language}"),
            &path,
        )
        .await;
        sqlx::query("UPDATE url_alias SET language = $1 WHERE id = $2")
            .bind(&language)
            .bind(other)
            .execute(&app.db)
            .await
            .unwrap();
        insert_alias(&app.db, LIVE_STAGE_ID, &format!("/item/{before}"), &path).await;
        let staged = insert_alias(&app.db, stage.id, &format!("/item/{after}"), &path).await;

        let operator = UserContext::administrator(Uuid::nil(), Vec::new());
        let review = app
            .stage()
            .review(stage.id, &operator, &resolution_from(&[], false))
            .await
            .expect("review");
        let alias = review
            .aliases
            .iter()
            .find(|a| a.id == staged)
            .expect("the staged alias");
        assert_eq!(
            alias.live_source.as_deref(),
            Some(format!("/item/{before}").as_str())
        );

        let cookies = admin_session(app).await;
        let (_, html) = get_ok(
            app,
            &cookies,
            &format!("{BASE}/{}/compare/url_alias:{staged}", stage.id),
        )
        .await;
        assert!(html.contains(&format!("/item/{before}")), "{html}");
        assert!(!html.contains(&format!("/item/{other_language}")), "{html}");
    });
}

/// A discard removes what its confirm page showed, or nothing: a staged
/// alias added to the item since, or a later edit of a pending revision,
/// sends the editor back to the confirm page with nothing removed.
#[test]
fn a_discard_refuses_what_changed_since_its_confirm() {
    run_test(async {
        let app = shared_app().await;
        let seed = seed(&app.db, "b430dx").await;
        let cookies = admin_session(app).await;

        // A staged item, and an alias to it staged after the page was shown.
        let path = format!("{}/discard/item:{}", seed.review_path(), seed.new_item);
        let (cookies, html) = get_ok(app, &cookies, &path).await;
        let late_path = format!("/b430-late-{}", Uuid::now_v7().simple());
        insert_alias(
            &app.db,
            seed.stage,
            &format!("/item/{}", seed.new_item),
            &late_path,
        )
        .await;
        let response = post_form(app, &cookies, &path, &posted_fields(&html, DISCARD_FORM)).await;
        assert_eq!(response.status(), StatusCode::SEE_OTHER);
        assert_eq!(location(&response), path, "back to the confirm page");
        let cookies = cookies_after(&cookies, &response);
        let kept: Option<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE id = $1")
            .bind(seed.new_item)
            .fetch_optional(&app.db)
            .await
            .unwrap();
        assert_eq!(kept, Some(seed.new_item), "nothing was removed");
        let (cookies, again) = get_ok(app, &cookies, &path).await;
        assert!(
            again.contains("This entry changed since you looked at it."),
            "{again}"
        );
        assert!(again.contains(&late_path), "what goes with it now: {again}");
        let response = post_form(app, &cookies, &path, &posted_fields(&again, DISCARD_FORM)).await;
        assert_eq!(location(&response), seed.review_path(), "removed this time");
        let cookies = cookies_after(&cookies, &response);

        // A pending revision edited on the stage after the page was shown.
        let path = format!("{}/discard/revision:{}", seed.review_path(), seed.live2);
        let (cookies, html) = get_ok(app, &cookies, &path).await;
        let edit = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, stage_id) \
             VALUES ($1, $2, $3, 'B430 live two', 1, '{}', $4, $5)",
        )
        .bind(edit)
        .bind(seed.live2)
        .bind(seed.author)
        .bind(chrono::Utc::now().timestamp())
        .bind(seed.stage)
        .execute(&app.db)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE stage_item_revision SET revision_id = $1 WHERE stage_id = $2 AND item_id = $3",
        )
        .bind(edit)
        .bind(seed.stage)
        .bind(seed.live2)
        .execute(&app.db)
        .await
        .unwrap();
        let response = post_form(app, &cookies, &path, &posted_fields(&html, DISCARD_FORM)).await;
        assert_eq!(
            location(&response),
            path,
            "the later edit is not discarded unseen"
        );
        let pending: Option<Uuid> = sqlx::query_scalar(
            "SELECT revision_id FROM stage_item_revision WHERE stage_id = $1 AND item_id = $2",
        )
        .bind(seed.stage)
        .bind(seed.live2)
        .fetch_optional(&app.db)
        .await
        .unwrap();
        assert_eq!(pending, Some(edit), "the edit is still on the stage");
    });
}

/// A stage with nothing skipped or held back offers to delete itself after
/// publishing, checked: left checked, the stage goes; unchecked, it stays.
/// A publisher who is not an administrator, holding `publish stages` and
/// the item and revision access compare asks, does each step.
#[test]
fn a_publisher_deletes_the_stage_after_publishing_only_when_asked() {
    run_test(async {
        let app = shared_app().await;
        let name = format!("b430pub_{}", Uuid::now_v7().simple());
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let publisher: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&name)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(publisher)
                .execute(&pool)
                .await
                .ok();
        });
        common::grant_via_role(
            app,
            publisher,
            &[
                "access administration pages",
                "publish stages",
                "use stages",
                "access content",
                // An item on an internal stage is seen by a role grant, and
                // its revisions by this or edit access: compare shows
                // fields only to who may read them.
                "view any content",
                "view revisions",
            ],
        )
        .await;
        let now = chrono::Utc::now().timestamp();
        for (delete, prefix) in [(true, "b430dy"), (false, "b430dn")] {
            let stage = create_stage(&app.db, prefix).await;
            let item =
                insert_item(&app.db, stage.id, publisher, "B430 lone page", "Lone", now).await;
            let cookies = app.login(&name, "test-password-123").await;
            let review_path = format!("{BASE}/{}", stage.id);
            let (cookies, review) = get_ok(app, &cookies, &review_path).await;
            let (cookies, compared) =
                get_ok(app, &cookies, &format!("{review_path}/compare/item:{item}")).await;
            assert!(compared.contains("Not on Live yet"), "{compared}");
            let response = post_form(
                app,
                &cookies,
                &format!("{review_path}/confirm"),
                &posted_fields(&review, REVIEW_FORM),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let cookies = cookies_after(&cookies, &response);
            let confirm = html_unescape(&body_text(response).await);
            let checkbox = inputs(&confirm)
                .into_iter()
                .find(|tag| attr(tag, "name") == Some("delete_stage"))
                .expect("the delete stage checkbox");
            assert!(
                checkbox.contains(" checked"),
                "checked by default: {checkbox}"
            );
            let mut fields = posted_fields(&confirm, PUBLISH_FORM);
            if !delete {
                fields.retain(|(k, _)| k != "delete_stage");
            }
            let response =
                post_form(app, &cookies, &format!("{review_path}/publish"), &fields).await;
            assert_eq!(response.status(), StatusCode::SEE_OTHER);
            let on: Uuid = sqlx::query_scalar("SELECT stage_id FROM item WHERE id = $1")
                .bind(item)
                .fetch_one(&app.db)
                .await
                .unwrap();
            assert_eq!(on, LIVE_STAGE_ID, "published");
            let left = Stage::find_by_id(&app.db, stage.id).await.unwrap();
            assert_eq!(left.is_some(), !delete, "deleted only when asked");
            let cookies = cookies_after(&cookies, &response);
            let (_, result) = get_ok(app, &cookies, &location(&response)).await;
            assert!(result.contains("B430 lone page"), "{result}");
        }
    });
}
