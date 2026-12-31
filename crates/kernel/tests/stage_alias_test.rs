#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
//! An item's web address belongs to its revision (BG15x).
//!
//! Before this part, an address was a row of `url_alias` that no revision
//! knew of: a stage edit of a Live item's address left the old address
//! answering in the stage, a publish left the old one beside the new, a
//! revert kept whatever address the item had, and a taken address was logged
//! and the item saved without it. Here, through real requests with a real
//! session and CSRF token:
//!
//! - an address changed in a stage answers in the stage only, and the old one
//!   keeps answering on Live but not in the stage;
//! - an address removed in a stage stops answering there, keeps answering on
//!   Live, and goes from Live at publish;
//! - a publish makes the new address current, a discard leaves Live as it
//!   was, and undoing a publish brings the old address back;
//! - no other item may take the stage's new address on Live meanwhile, by the
//!   form, the JSON API, an import or a config import, and of two concurrent
//!   saves of one address exactly one keeps it;
//! - a revert to a revision that recorded an address restores it, and one to
//!   a revision saved before addresses were recorded keeps the current one;
//! - a translation's address cannot be changed inside a stage;
//! - an item's extra addresses keep answering through all of it.
//!
//! Each test makes its own items, stages and accounts and removes them when
//! it ends.
//!
//! Requires Postgres and Redis; runs in CI.

mod common;

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app, test_ip_for};
use uuid::Uuid;

use trovato_kernel::models::stage::LIVE_STAGE_ID;

// =============================================================================
// Requests
// =============================================================================

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

/// GET `path` as `cookies` (empty for an anonymous visitor).
async fn get(app: &TestApp, cookies: &str, path: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(path)
                .header("x-forwarded-for", test_ip_for(cookies))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, body_string(response).await)
}

/// Whether `path` serves the item titled `title` to `cookies`.
async fn serves(app: &TestApp, cookies: &str, path: &str, title: &str) -> bool {
    let (status, body) = get(app, cookies, path).await;
    status == StatusCode::OK && body.contains(title)
}

/// The CSRF token of `cookies`'s session, from a page's meta tag.
async fn csrf(app: &TestApp, cookies: &str) -> String {
    let (_, html) = get(app, cookies, "/user/profile").await;
    let marker = r#"<meta name="csrf-token" content=""#;
    let start = html.find(marker).expect("a csrf-token meta tag") + marker.len();
    let end = start + html[start..].find('"').unwrap();
    html[start..end].to_string()
}

/// POST `body` as JSON to `path` with the session's token.
async fn post_json(
    app: &TestApp,
    cookies: &str,
    path: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let token = csrf(app, cookies).await;
    post_json_with(app, cookies, &token, path, body).await
}

/// [`post_json`] with a token already read, for requests sent at once.
async fn post_json_with(
    app: &TestApp,
    cookies: &str,
    token: &str,
    path: &str,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    let response = app
        .request_with_cookies(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-csrf-token", token)
                .header("x-forwarded-for", test_ip_for(cookies))
                .body(Body::from(body.to_string()))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let text = body_string(response).await;
    (
        status,
        serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text)),
    )
}

async fn api_get(app: &TestApp, cookies: &str, path: &str) -> (StatusCode, serde_json::Value) {
    let (status, text) = get(app, cookies, path).await;
    (
        status,
        serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text)),
    )
}

fn input_value(html: &str, name: &str) -> Option<String> {
    let needle = format!(r#"name="{name}""#);
    let at = html.find(&needle)?;
    let start = html[..at].rfind('<')?;
    let end = at + html[at..].find('>')?;
    let tag = &html[start..end];
    let vat = tag.find(r#"value=""#)? + 7;
    let vend = tag[vat..].find('"')? + vat;
    Some(tag[vat..vend].to_string())
}

/// Open the form at `form_uri` and post it with `fields` (already encoded)
/// after its own `_token` and `_form_build_id`.
async fn submit_form(
    app: &TestApp,
    cookies: &str,
    form_uri: &str,
    post_uri: &str,
    fields: &str,
) -> axum::response::Response {
    let (status, html) = get(app, cookies, form_uri).await;
    assert_eq!(status, StatusCode::OK, "GET {form_uri}: {html}");
    let at = html
        .find(r#"name="_form_build_id""#)
        .expect("a form build id");
    let scoped = &html[html[..at].rfind("<form").unwrap()..];
    let body = format!(
        "_token={}&_form_build_id={}&{fields}",
        urlencoding::encode(&input_value(scoped, "_token").unwrap()),
        urlencoding::encode(&input_value(scoped, "_form_build_id").unwrap()),
    );
    app.request_with_cookies(
        Request::post(post_uri)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header("x-forwarded-for", test_ip_for(cookies))
            .body(Body::from(body))
            .unwrap(),
        cookies,
    )
    .await
}

/// Make `stage` the session's stage (Live included).
async fn switch(app: &TestApp, cookies: &str, stage: Uuid) {
    let (status, body) = post_json(
        app,
        cookies,
        "/admin/stage/switch",
        serde_json::json!({ "stage_id": stage.to_string() }),
    )
    .await;
    assert!(status.is_success(), "switch to {stage}: {status} {body}");
}

// =============================================================================
// Fixtures, each removed when the test ends
// =============================================================================

/// A short unique token for titles and addresses.
fn unique() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

/// Stages the test made: everything on them goes when it ends, after the
/// items (cleanups run last registered first, so this is registered first).
#[derive(Clone, Default)]
struct Owned {
    stages: Arc<Mutex<Vec<Uuid>>>,
    publishes: Arc<Mutex<Vec<Uuid>>>,
    items: Arc<Mutex<Vec<Uuid>>>,
}

impl Owned {
    fn new(app: &TestApp) -> Self {
        let owned = Self::default();
        let this = owned.clone();
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let items: Vec<Uuid> = this.items.lock().unwrap().clone();
            let sources: Vec<String> = items.iter().map(|id| format!("/item/{id}")).collect();
            sqlx::query("DELETE FROM url_alias WHERE source = ANY($1)")
                .bind(&sources)
                .execute(&pool)
                .await
                .ok();
            sqlx::query("DELETE FROM item WHERE id = ANY($1)")
                .bind(&items)
                .execute(&pool)
                .await
                .ok();
            let publishes: Vec<Uuid> = this.publishes.lock().unwrap().clone();
            let mut stages: Vec<Uuid> = this.stages.lock().unwrap().clone();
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
                "DELETE FROM stage_config WHERE tag_id = ANY($1)",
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

    async fn stage(&self, app: &TestApp) -> Uuid {
        let id = common::create_test_stage(app, "bg15x").await;
        self.stages.lock().unwrap().push(id);
        id
    }

    fn item(&self, id: Uuid) -> Uuid {
        self.items.lock().unwrap().push(id);
        id
    }

    fn publish(&self, id: Uuid) -> Uuid {
        self.publishes.lock().unwrap().push(id);
        id
    }
}

/// An administrator's session, the account removed when the test ends.
async fn admin(app: &TestApp, prefix: &str) -> String {
    common::owned_login(app, prefix, true).await.1
}

/// The id of the item titled `title`, if one was saved.
async fn item_titled(app: &TestApp, title: &str) -> Option<Uuid> {
    sqlx::query_scalar("SELECT id FROM item WHERE title = $1")
        .bind(title)
        .fetch_optional(&app.db)
        .await
        .expect("look the item up")
}

/// A published page titled `title` at `alias`, made through the JSON API on
/// the session's stage.
async fn page(app: &TestApp, owned: &Owned, cookies: &str, title: &str, alias: &str) -> Uuid {
    let (status, body) = post_json(
        app,
        cookies,
        "/item/add/page",
        serde_json::json!({ "title": title, "status": 1, "url_alias": alias }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create {title}: {body}");
    let id = item_titled(app, title).await.expect("the page was saved");
    owned.item(id);
    id
}

/// Save `id` through the JSON API with `body` (on the session's stage).
async fn edit(
    app: &TestApp,
    cookies: &str,
    id: Uuid,
    body: serde_json::Value,
) -> (StatusCode, serde_json::Value) {
    post_json(app, cookies, &format!("/item/{id}/edit"), body).await
}

/// Change `id`'s address to `alias` (empty to remove it) through the JSON API.
async fn set_alias(app: &TestApp, cookies: &str, id: Uuid, alias: &str) {
    let (status, body) = edit(app, cookies, id, serde_json::json!({ "url_alias": alias })).await;
    assert_eq!(status, StatusCode::OK, "save {id} at {alias:?}: {body}");
}

/// The addresses of `id` on `stage`, sorted.
async fn rows_on(app: &TestApp, id: Uuid, stage: Uuid) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT alias FROM url_alias WHERE source = $1 AND stage_id = $2 ORDER BY alias",
    )
    .bind(format!("/item/{id}"))
    .bind(stage)
    .fetch_all(&app.db)
    .await
    .expect("read the item's addresses")
}

/// How many rows of `url_alias` hold `alias`, on any stage.
async fn holders_of(app: &TestApp, alias: &str) -> Vec<String> {
    sqlx::query_scalar("SELECT source FROM url_alias WHERE alias = $1 ORDER BY source")
        .bind(alias)
        .fetch_all(&app.db)
        .await
        .expect("read who holds the address")
}

/// Whether a 422 body names `field` with `code`.
fn refuses(body: &serde_json::Value, field: &str, code: &str) -> bool {
    body.to_string().contains(field) && body.to_string().contains(code)
}

/// Review and publish `stage`, skipping every conflict; the publish record.
async fn publish(app: &TestApp, owned: &Owned, cookies: &str, stage: Uuid) -> Uuid {
    let (status, review) = api_get(app, cookies, &format!("/api/v1/stages/{stage}/review")).await;
    assert_eq!(status, StatusCode::OK, "review: {review}");
    let (status, outcome) = post_json(
        app,
        cookies,
        &format!("/api/v1/stages/{stage}/publish"),
        serde_json::json!({ "fingerprint": review["fingerprint"], "overwrite": [] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "publish: {outcome}");
    let id = outcome["publish_id"]
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
        .unwrap_or_else(|| panic!("a publish record: {outcome}"));
    owned.publish(id)
}

/// Undo publish `publish_id`, which must have no conflict.
async fn undo(app: &TestApp, owned: &Owned, cookies: &str, publish_id: Uuid) {
    let (status, review) = post_json(
        app,
        cookies,
        &format!("/api/v1/stage-publishes/{publish_id}/undo"),
        serde_json::json!({ "review": true, "overwrite": [] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "undo review: {review}");
    assert_eq!(
        review["conflicts"].as_array().map(Vec::len),
        Some(0),
        "a clean undo: {review}"
    );
    let (status, outcome) = post_json(
        app,
        cookies,
        &format!("/api/v1/stage-publishes/{publish_id}/undo"),
        serde_json::json!({ "fingerprint": review["fingerprint"], "overwrite": [] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "undo: {outcome}");
    if let Some(id) = outcome["publish_id"]
        .as_str()
        .and_then(|s| Uuid::parse_str(s).ok())
    {
        owned.publish(id);
    }
}

// =============================================================================
// A stage's address
// =============================================================================

/// An address changed in a stage answers in the stage only: Live keeps the
/// old one, and the old one no longer answers in the stage.
#[test]
fn an_address_changed_in_a_stage_moves_only_the_stage() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(app);
        let cookies = admin(app, "bg15x_change").await;
        let stage = owned.stage(app).await;
        let token = unique();
        let title = format!("BG15x change {token}");
        let (old, new) = (format!("/bg15x-old-{token}"), format!("/bg15x-new-{token}"));
        let id = page(app, &owned, &cookies, &title, &old).await;

        switch(app, &cookies, stage).await;
        set_alias(app, &cookies, id, &new).await;

        assert_eq!(rows_on(app, id, LIVE_STAGE_ID).await, vec![old.clone()]);
        assert!(
            serves(app, "", &old, &title).await,
            "Live keeps the old address"
        );
        assert!(
            !serves(app, "", &new, &title).await,
            "Live has not the new one"
        );
        assert!(
            serves(app, &cookies, &new, &title).await,
            "the stage answers at the new one"
        );
        assert!(
            !serves(app, &cookies, &old, &title).await,
            "the old address does not answer in the stage"
        );
        // The edit form in the stage shows the stage's address.
        let (_, form) = get(app, &cookies, &format!("/item/{id}/edit")).await;
        assert_eq!(
            input_value(&form, "url_alias")
                .map(|v| v.replace("&#x2F;", "/"))
                .as_deref(),
            Some(new.as_str())
        );
    });
}

/// An address removed in a stage no longer answers there, still answers on
/// Live, and goes from Live at publish.
#[test]
fn an_address_removed_in_a_stage_goes_at_publish() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(app);
        let cookies = admin(app, "bg15x_remove").await;
        let stage = owned.stage(app).await;
        let token = unique();
        let title = format!("BG15x remove {token}");
        let old = format!("/bg15x-gone-{token}");
        let id = page(app, &owned, &cookies, &title, &old).await;

        switch(app, &cookies, stage).await;
        set_alias(app, &cookies, id, "").await;

        assert!(
            serves(app, "", &old, &title).await,
            "Live keeps the address"
        );
        assert!(
            !serves(app, &cookies, &old, &title).await,
            "the stage no longer answers at it"
        );
        assert!(
            serves(app, &cookies, &format!("/item/{id}"), &title).await,
            "the item is still there in the stage"
        );

        publish(app, &owned, &cookies, stage).await;
        assert!(
            !serves(app, "", &old, &title).await,
            "the address went at publish"
        );
        assert!(rows_on(app, id, LIVE_STAGE_ID).await.is_empty());
    });
}

/// A publish makes the stage's address current; undoing the publish puts
/// the old one back.
#[test]
fn publish_makes_the_new_address_current_and_undo_restores_the_old() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(app);
        let cookies = admin(app, "bg15x_publish").await;
        let stage = owned.stage(app).await;
        let token = unique();
        let title = format!("BG15x publish {token}");
        let (old, new) = (format!("/bg15x-was-{token}"), format!("/bg15x-is-{token}"));
        let id = page(app, &owned, &cookies, &title, &old).await;

        switch(app, &cookies, stage).await;
        set_alias(app, &cookies, id, &new).await;
        let published = publish(app, &owned, &cookies, stage).await;

        assert!(
            serves(app, "", &new, &title).await,
            "Live answers at the new address"
        );
        assert!(
            !serves(app, "", &old, &title).await,
            "the old one is replaced"
        );
        assert_eq!(rows_on(app, id, LIVE_STAGE_ID).await, vec![new.clone()]);
        let canonical =
            trovato_kernel::models::UrlAlias::get_canonical_alias(&app.db, &format!("/item/{id}"))
                .await
                .unwrap();
        assert_eq!(canonical.as_deref(), Some(new.as_str()));

        switch(app, &cookies, LIVE_STAGE_ID).await;
        undo(app, &owned, &cookies, published).await;
        assert!(
            serves(app, "", &old, &title).await,
            "the undo restores the old address"
        );
        assert!(
            !serves(app, "", &new, &title).await,
            "and takes the new one away"
        );
        assert_eq!(rows_on(app, id, LIVE_STAGE_ID).await, vec![old.clone()]);
        assert_eq!(
            current_alias(app, id).await,
            Some(old.clone()),
            "the revision the undo puts back records the old address"
        );
    });
}

/// A discard of the stage's edit leaves Live as it was, and the stage
/// answers at Live's address again.
#[test]
fn discard_leaves_live_as_it_was() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(app);
        let cookies = admin(app, "bg15x_discard").await;
        let stage = owned.stage(app).await;
        let token = unique();
        let title = format!("BG15x discard {token}");
        let (old, new) = (
            format!("/bg15x-keep-{token}"),
            format!("/bg15x-drop-{token}"),
        );
        let id = page(app, &owned, &cookies, &title, &old).await;

        switch(app, &cookies, stage).await;
        set_alias(app, &cookies, id, &new).await;
        let (status, body) = post_json(
            app,
            &cookies,
            &format!("/api/v1/stages/{stage}/discard"),
            serde_json::json!({ "entity": format!("revision:{id}") }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "discard: {body}");

        assert_eq!(rows_on(app, id, LIVE_STAGE_ID).await, vec![old.clone()]);
        assert!(
            rows_on(app, id, stage).await.is_empty(),
            "the stage's row went"
        );
        assert!(serves(app, "", &old, &title).await);
        assert!(
            serves(app, &cookies, &old, &title).await,
            "the stage sees Live's again"
        );
        assert!(!serves(app, &cookies, &new, &title).await);
        assert!(!serves(app, "", &new, &title).await);
    });
}

// =============================================================================
// Claims
// =============================================================================

/// While a stage holds an item's new address, no other item takes it on
/// Live: not by the form, the JSON API, an import or a config import.
#[test]
fn a_second_item_cannot_take_the_stage_address_on_live() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(app);
        let cookies = admin(app, "bg15x_claim").await;
        let stage = owned.stage(app).await;
        let token = unique();
        let (old, new) = (
            format!("/bg15x-mine-{token}"),
            format!("/bg15x-held-{token}"),
        );
        let first = page(app, &owned, &cookies, &format!("BG15x first {token}"), &old).await;
        let other_title = format!("BG15x other {token}");
        let other_alias = format!("/bg15x-other-{token}");
        let other = page(app, &owned, &cookies, &other_title, &other_alias).await;

        switch(app, &cookies, stage).await;
        set_alias(app, &cookies, first, &new).await;
        switch(app, &cookies, LIVE_STAGE_ID).await;

        // The JSON API: a create and an edit are refused at the field.
        let json_title = format!("BG15x json {token}");
        let (status, body) = post_json(
            app,
            &cookies,
            "/item/add/page",
            serde_json::json!({ "title": json_title, "status": 1, "url_alias": new }),
        )
        .await;
        if let Some(id) = item_titled(app, &json_title).await {
            owned.item(id);
        }
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert!(refuses(&body, "url_alias", "unique"), "{body}");
        assert!(
            item_titled(app, &json_title).await.is_none(),
            "nothing was saved"
        );

        let (status, body) = edit(
            app,
            &cookies,
            other,
            serde_json::json!({ "title": "BG15x renamed", "url_alias": new }),
        )
        .await;
        assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
        assert!(refuses(&body, "url_alias", "unique"), "{body}");
        let kept: String = sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
            .bind(other)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(kept, other_title, "the refused edit saved nothing");
        assert_eq!(
            rows_on(app, other, LIVE_STAGE_ID).await,
            vec![other_alias.clone()]
        );

        // The form: the add form comes back with the error on the field.
        let form_title = format!("BG15x form {token}");
        let response = submit_form(
            app,
            &cookies,
            "/item/add/page",
            "/item/add/page",
            &format!(
                "title={}&body=x&status=1&url_alias={}",
                urlencoding::encode(&form_title),
                urlencoding::encode(&new)
            ),
        )
        .await;
        let status = response.status();
        let html = body_string(response).await;
        if let Some(id) = item_titled(app, &form_title).await {
            owned.item(id);
        }
        assert_ne!(status, StatusCode::SEE_OTHER, "the form did not save");
        assert!(
            item_titled(app, &form_title).await.is_none(),
            "nothing was saved"
        );
        assert!(
            html.contains("already in use"),
            "the field says why: {html}"
        );

        // An import naming the other item at the address fails.
        let record = serde_json::json!({
            "type": "alias", "id": Uuid::now_v7(), "source": format!("/item/{other}"),
            "alias": new, "created": 1_500_000_000, "changed": 1_500_000_000
        });
        let imported = trovato_kernel::import::import(
            &app.state,
            std::io::Cursor::new(format!("{record}\n")),
            false,
        )
        .await;
        assert!(imported.is_err(), "the import is refused: {imported:?}");

        // So does a config import of an alias of the other item.
        let entity = trovato_kernel::config_storage::ConfigEntity::UrlAlias(
            trovato_kernel::models::UrlAlias {
                id: Uuid::now_v7(),
                source: format!("/item/{other}"),
                alias: new.clone(),
                language: "en".to_string(),
                stage_id: LIVE_STAGE_ID,
                created: 1_500_000_000,
                changed: 1_500_000_000,
            },
        );
        let saved = app.config_storage().save(&entity).await;
        assert!(saved.is_err(), "the config import is refused");

        assert_eq!(
            holders_of(app, &new).await,
            vec![format!("/item/{first}")],
            "the stage's item alone holds the address"
        );
    });
}

/// Two saves of one address at once: exactly one keeps it, the other is
/// refused at the field and saves nothing.
#[test]
fn two_concurrent_saves_of_one_address_leave_exactly_one() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(app);
        let cookies = admin(app, "bg15x_race").await;
        let token = unique();
        let a = page(
            app,
            &owned,
            &cookies,
            &format!("BG15x race a {token}"),
            &format!("/bg15x-ra-{token}"),
        )
        .await;
        let b = page(
            app,
            &owned,
            &cookies,
            &format!("BG15x race b {token}"),
            &format!("/bg15x-rb-{token}"),
        )
        .await;
        let wanted = format!("/bg15x-race-{token}");

        let body = serde_json::json!({ "url_alias": wanted });
        let token = csrf(app, &cookies).await;
        let (path_a, path_b) = (format!("/item/{a}/edit"), format!("/item/{b}/edit"));
        let ((sa, ba), (sb, bb)) = tokio::join!(
            post_json_with(app, &cookies, &token, &path_a, body.clone()),
            post_json_with(app, &cookies, &token, &path_b, body.clone())
        );
        let statuses = [sa, sb];
        assert_eq!(
            statuses.iter().filter(|s| **s == StatusCode::OK).count(),
            1,
            "one save keeps the address: {sa} {ba} / {sb} {bb}"
        );
        assert_eq!(
            statuses
                .iter()
                .filter(|s| **s == StatusCode::UNPROCESSABLE_ENTITY)
                .count(),
            1,
            "the other is refused: {sa} {ba} / {sb} {bb}"
        );
        assert_eq!(holders_of(app, &wanted).await.len(), 1);
    });
}

// =============================================================================
// Revisions
// =============================================================================

/// A revert to a revision that recorded its address restores it; a revert
/// to one saved before addresses were recorded keeps the current address.
#[test]
fn reverting_restores_a_recorded_address_and_keeps_an_unrecorded_one() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(app);
        let cookies = admin(app, "bg15x_revert").await;
        let token = unique();
        let title = format!("BG15x revert {token}");
        let (first, second) = (format!("/bg15x-r1-{token}"), format!("/bg15x-r2-{token}"));
        let id = page(app, &owned, &cookies, &title, &first).await;
        let recorded: Uuid =
            sqlx::query_scalar("SELECT current_revision_id FROM item WHERE id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        // A revision as one saved before this part: no address recorded.
        let unrecorded = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log, tenant_id) \
             SELECT $1, r.item_id, r.author_id, r.title, r.status, r.fields, r.created + 1, 'old', r.tenant_id \
             FROM item_revision r WHERE r.id = $2",
        )
        .bind(unrecorded)
        .bind(recorded)
        .execute(&app.db)
        .await
        .expect("an unrecorded revision");
        set_alias(app, &cookies, id, &second).await;

        let user = trovato_kernel::tap::UserContext::administrator(
            sqlx::query_scalar("SELECT author_id FROM item WHERE id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap(),
            vec!["administer site".to_string()],
        );

        app.state
            .items()
            .revert_to_revision(id, recorded, &user)
            .await
            .expect("revert to the first revision");
        assert_eq!(rows_on(app, id, LIVE_STAGE_ID).await, vec![first.clone()]);
        assert!(serves(app, "", &first, &title).await, "its address is back");
        assert!(!serves(app, "", &second, &title).await);

        app.state
            .items()
            .revert_to_revision(id, unrecorded, &user)
            .await
            .expect("revert to the unrecorded revision");
        assert_eq!(
            rows_on(app, id, LIVE_STAGE_ID).await,
            vec![first.clone()],
            "an unrecorded revision keeps the current address"
        );
    });
}

// =============================================================================
// Translations
// =============================================================================

/// The one network wide Spanish row, shared with the other tests that add it.
static SPANISH: common::SiteLock = common::SiteLock::new("language_es");

/// Make Spanish a language of the site for this test, removed afterwards if
/// this test added it.
async fn ensure_spanish(app: &TestApp) {
    SPANISH.hold().await;
    let added = sqlx::query(
        "INSERT INTO language (id, label, weight, is_default, direction) \
         VALUES ('es', 'Spanish', 1, false, 'ltr') ON CONFLICT (id) DO NOTHING",
    )
    .execute(&app.db)
    .await
    .expect("insert language")
    .rows_affected()
        > 0;
    app.state.reload_languages().await.expect("reload");
    if added {
        let db = app.db.clone();
        let state = app.state.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM language WHERE id = 'es'")
                .execute(&db)
                .await;
            let _ = state.reload_languages().await;
        });
    }
}

/// A translation's address is changed on Live only: in a stage the change
/// is refused with a message saying so, and Live's stays.
#[test]
fn a_translation_address_change_in_a_stage_is_refused() {
    run_test(async {
        let app = shared_app().await;
        ensure_spanish(app).await;
        let owned = Owned::new(app);
        let cookies = admin(app, "bg15x_translation").await;
        let stage = owned.stage(app).await;
        let token = unique();
        let id = page(
            app,
            &owned,
            &cookies,
            &format!("BG15x translated {token}"),
            &format!("/bg15x-en-{token}"),
        )
        .await;
        let translated = format!("/bg15x-es-{token}");
        let row = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO url_alias (id, source, alias, language, stage_id, created, changed) \
             VALUES ($1, $2, $3, 'es', $4, 1, 1)",
        )
        .bind(row)
        .bind(format!("/item/{id}"))
        .bind(&translated)
        .bind(LIVE_STAGE_ID)
        .execute(&app.db)
        .await
        .expect("a translation's address");

        switch(app, &cookies, stage).await;
        let form = format!("/admin/structure/aliases/{row}/edit");
        let response = submit_form(
            app,
            &cookies,
            &form,
            &form,
            &format!(
                "source={}&alias={}&language=es",
                urlencoding::encode(&format!("/item/{id}")),
                urlencoding::encode(&format!("/bg15x-es2-{token}"))
            ),
        )
        .await;
        let status = response.status();
        let html = body_string(response).await;
        assert_ne!(
            status,
            StatusCode::SEE_OTHER,
            "the change is refused: {html}"
        );
        assert!(html.contains("on Live"), "the refusal says where: {html}");
        let stored: Vec<(String, Uuid)> =
            sqlx::query_as("SELECT alias, stage_id FROM url_alias WHERE id = $1")
                .bind(row)
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(
            stored,
            vec![(translated, LIVE_STAGE_ID)],
            "Live's is unchanged"
        );
    });
}

// =============================================================================
// Extra addresses
// =============================================================================

/// An item's extra addresses (older rows beside its canonical one) keep
/// answering after a Live save, a stage change of the canonical address and
/// its publish.
#[test]
fn extra_addresses_keep_answering() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(app);
        let cookies = admin(app, "bg15x_extra").await;
        let stage = owned.stage(app).await;
        let token = unique();
        let title = format!("BG15x extra {token}");
        let (main, extra, moved) = (
            format!("/bg15x-main-{token}"),
            format!("/bg15x-extra-{token}"),
            format!("/bg15x-moved-{token}"),
        );
        let id = page(app, &owned, &cookies, &title, &main).await;
        sqlx::query(
            "INSERT INTO url_alias (id, source, alias, language, stage_id, created, changed) \
             VALUES ($1, $2, $3, 'en', $4, 1, 1)",
        )
        .bind(Uuid::now_v7())
        .bind(format!("/item/{id}"))
        .bind(&extra)
        .bind(LIVE_STAGE_ID)
        .execute(&app.db)
        .await
        .expect("an extra address");

        let renamed = format!("{title} renamed");
        let (status, body) = edit(app, &cookies, id, serde_json::json!({ "title": renamed })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(serves(app, "", &main, &renamed).await, "after a Live save");
        assert!(
            serves(app, "", &extra, &renamed).await,
            "the extra, after a Live save"
        );

        switch(app, &cookies, stage).await;
        set_alias(app, &cookies, id, &moved).await;
        assert!(
            serves(app, "", &extra, &renamed).await,
            "the extra on Live, during the stage"
        );
        assert!(
            serves(app, &cookies, &extra, &renamed).await,
            "and in the stage"
        );
        publish(app, &owned, &cookies, stage).await;
        assert!(
            serves(app, "", &moved, &renamed).await,
            "the new address after publish"
        );
        assert!(
            serves(app, "", &extra, &renamed).await,
            "the extra after publish"
        );
        assert_eq!(
            rows_on(app, id, LIVE_STAGE_ID).await,
            vec![extra.clone(), moved.clone()]
        );
    });
}

/// A stage save that gives an item back Live's address leaves the stage's
/// other addresses of the item alone: only what a revision wrote there goes.
#[test]
fn a_stage_keeps_its_extra_address_when_the_item_takes_lives_back() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(app);
        let cookies = admin(app, "bg15x_stage_extra").await;
        let stage = owned.stage(app).await;
        let token = unique();
        let title = format!("BG15x stage extra {token}");
        let (live, moved, extra) = (
            format!("/bg15x-sl-{token}"),
            format!("/bg15x-sm-{token}"),
            format!("/bg15x-sx-{token}"),
        );
        let id = page(app, &owned, &cookies, &title, &live).await;
        // An address of the item the stage holds beside its revision's.
        sqlx::query(
            "INSERT INTO url_alias (id, source, alias, language, stage_id, created, changed) \
             VALUES ($1, $2, $3, 'en', $4, 1, 1)",
        )
        .bind(Uuid::now_v7())
        .bind(format!("/item/{id}"))
        .bind(&extra)
        .bind(stage)
        .execute(&app.db)
        .await
        .expect("a stage's extra address");

        switch(app, &cookies, stage).await;
        set_alias(app, &cookies, id, &moved).await;
        set_alias(app, &cookies, id, &live).await;

        assert_eq!(rows_on(app, id, stage).await, vec![extra.clone()]);
        assert!(
            serves(app, &cookies, &live, &title).await,
            "Live's address again"
        );
        assert!(
            serves(app, &cookies, &extra, &title).await,
            "the stage's extra stays"
        );
        assert!(!serves(app, &cookies, &moved, &title).await);

        // The stage's extra is not the item's address there: the form shows
        // Live's, and a save that leaves the field as shown records Live's.
        let shown = || async {
            let (_, form) = get(app, &cookies, &format!("/item/{id}/edit")).await;
            input_value(&form, "url_alias").map(|v| v.replace("&#x2F;", "/"))
        };
        assert_eq!(shown().await.as_deref(), Some(live.as_str()));
        let renamed = format!("{title} again");
        let (status, body) = edit(app, &cookies, id, serde_json::json!({ "title": renamed })).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(shown().await.as_deref(), Some(live.as_str()));
        assert_eq!(
            pending_alias(app, stage, id).await,
            Some(live.clone()),
            "the stage's revision records Live's address"
        );
    });
}

/// The address the stage's pending revision of `id` records.
async fn pending_alias(app: &TestApp, stage: Uuid, id: Uuid) -> Option<String> {
    sqlx::query_scalar(
        "SELECT r.alias FROM stage_item_revision p JOIN item_revision r ON r.id = p.revision_id \
         WHERE p.stage_id = $1 AND p.item_id = $2",
    )
    .bind(stage)
    .bind(id)
    .fetch_one(&app.db)
    .await
    .expect("the stage's revision")
}

/// The address the current revision of `id` records.
async fn current_alias(app: &TestApp, id: Uuid) -> Option<String> {
    sqlx::query_scalar(
        "SELECT r.alias FROM item i JOIN item_revision r ON r.id = i.current_revision_id \
         WHERE i.id = $1",
    )
    .bind(id)
    .fetch_one(&app.db)
    .await
    .expect("the current revision")
}

/// Add an extra Live address `alias` to item `id`, older than its own.
async fn add_extra(app: &TestApp, id: Uuid, alias: &str) {
    sqlx::query(
        "INSERT INTO url_alias (id, source, alias, language, stage_id, created, changed) \
         VALUES ($1, $2, $3, 'en', $4, 1, 1)",
    )
    .bind(Uuid::now_v7())
    .bind(format!("/item/{id}"))
    .bind(alias)
    .bind(LIVE_STAGE_ID)
    .execute(&app.db)
    .await
    .expect("an extra address");
}

/// A stage can make one of the item's extra Live addresses its address: the
/// publish makes it the item's only row there, and undoing the publish
/// brings both of Live's rows back.
#[test]
fn a_stage_can_take_an_extra_live_address_of_its_item() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(app);
        let cookies = admin(app, "bg15x_take_extra").await;
        let stage = owned.stage(app).await;
        let token = unique();
        let title = format!("BG15x take extra {token}");
        let (main, extra) = (format!("/bg15x-tm-{token}"), format!("/bg15x-tx-{token}"));
        let id = page(app, &owned, &cookies, &title, &main).await;
        add_extra(app, id, &extra).await;

        switch(app, &cookies, stage).await;
        set_alias(app, &cookies, id, &extra).await;
        assert!(serves(app, &cookies, &extra, &title).await);
        assert!(!serves(app, &cookies, &main, &title).await);
        assert!(serves(app, "", &main, &title).await, "Live keeps its own");

        let published = publish(app, &owned, &cookies, stage).await;
        assert_eq!(rows_on(app, id, LIVE_STAGE_ID).await, vec![extra.clone()]);
        assert!(serves(app, "", &extra, &title).await);
        assert_eq!(current_alias(app, id).await, Some(extra.clone()));

        undo(app, &owned, &cookies, published).await;
        let mut both = vec![extra.clone(), main.clone()];
        both.sort();
        assert_eq!(rows_on(app, id, LIVE_STAGE_ID).await, both);
        assert!(serves(app, "", &main, &title).await);
    });
}

/// A stage that moved off one of the item's extra Live addresses gives it
/// back: it answers in the stage again and stays at publish.
#[test]
fn a_stage_gives_back_an_extra_it_moves_off() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(app);
        let cookies = admin(app, "bg15x_back_extra").await;
        let stage = owned.stage(app).await;
        let token = unique();
        let title = format!("BG15x back extra {token}");
        let (main, extra, other) = (
            format!("/bg15x-bm-{token}"),
            format!("/bg15x-bx-{token}"),
            format!("/bg15x-bo-{token}"),
        );
        let id = page(app, &owned, &cookies, &title, &main).await;
        add_extra(app, id, &extra).await;

        switch(app, &cookies, stage).await;
        set_alias(app, &cookies, id, &extra).await;
        set_alias(app, &cookies, id, &other).await;
        assert!(
            serves(app, &cookies, &extra, &title).await,
            "the extra again"
        );
        assert!(serves(app, &cookies, &other, &title).await);

        publish(app, &owned, &cookies, stage).await;
        let mut kept = vec![extra.clone(), other.clone()];
        kept.sort();
        assert_eq!(rows_on(app, id, LIVE_STAGE_ID).await, kept);
    });
}

/// A publish that skips an item's revision (Live changed it meanwhile)
/// leaves the item's Live address as it is: the stage keeps its new one.
#[test]
fn a_skipped_revision_keeps_the_live_address() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(app);
        let cookies = admin(app, "bg15x_skip_keep").await;
        let stage = owned.stage(app).await;
        let token = unique();
        let title = format!("BG15x skip keep {token}");
        let (old, new) = (format!("/bg15x-ko-{token}"), format!("/bg15x-kn-{token}"));
        let id = page(app, &owned, &cookies, &title, &old).await;

        switch(app, &cookies, stage).await;
        set_alias(app, &cookies, id, &new).await;
        switch(app, &cookies, LIVE_STAGE_ID).await;
        let renamed = format!("{title} on Live");
        let (status, body) = edit(app, &cookies, id, serde_json::json!({ "title": renamed })).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        publish(app, &owned, &cookies, stage).await;
        assert_eq!(rows_on(app, id, LIVE_STAGE_ID).await, vec![old.clone()]);
        assert!(
            serves(app, "", &old, &renamed).await,
            "Live keeps its address"
        );
        assert_eq!(rows_on(app, id, stage).await, vec![new.clone()]);
    });
}

/// The stage's row of an item's address and its removal of the Live row are
/// the pending revision's: discarding either alone is refused, and nothing
/// changes; the revision's discard takes both.
#[test]
fn a_revisions_address_is_discarded_with_the_revision() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(app);
        let cookies = admin(app, "bg15x_discard_part").await;
        let stage = owned.stage(app).await;
        let token = unique();
        let title = format!("BG15x discard part {token}");
        let (old, new) = (format!("/bg15x-po-{token}"), format!("/bg15x-pn-{token}"));
        let id = page(app, &owned, &cookies, &title, &old).await;
        switch(app, &cookies, stage).await;
        set_alias(app, &cookies, id, &new).await;

        let staged: Uuid =
            sqlx::query_scalar("SELECT id FROM url_alias WHERE item_id = $1 AND stage_id = $2")
                .bind(id)
                .bind(stage)
                .fetch_one(&app.db)
                .await
                .unwrap();
        let live: Uuid =
            sqlx::query_scalar("SELECT id FROM url_alias WHERE item_id = $1 AND stage_id = $2")
                .bind(id)
                .bind(LIVE_STAGE_ID)
                .fetch_one(&app.db)
                .await
                .unwrap();
        for entity in [
            format!("url_alias:{staged}"),
            format!("url_alias:{new}"),
            format!("deletion:url_alias:{live}"),
        ] {
            let (status, body) = post_json(
                app,
                &cookies,
                &format!("/api/v1/stages/{stage}/discard"),
                serde_json::json!({ "entity": entity }),
            )
            .await;
            assert!(
                status.is_client_error(),
                "discarding {entity} alone is refused: {status} {body}"
            );
        }
        assert_eq!(rows_on(app, id, stage).await, vec![new.clone()]);
        assert!(serves(app, &cookies, &new, &title).await);
        assert!(!serves(app, &cookies, &old, &title).await);

        let (status, body) = post_json(
            app,
            &cookies,
            &format!("/api/v1/stages/{stage}/discard"),
            serde_json::json!({ "entity": format!("revision:{id}") }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "discard: {body}");
        assert!(rows_on(app, id, stage).await.is_empty());
        assert!(serves(app, &cookies, &old, &title).await);
    });
}

/// A stage listing links an item at the address the stage answers at: the
/// stage's new one, or the item's own path once the stage removed it.
#[test]
fn stage_listings_link_to_the_stage_address() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(app);
        let cookies = admin(app, "bg15x_links").await;
        let stage = owned.stage(app).await;
        let token = unique();
        let title = format!("BG15x links {token}");
        let (old, new) = (format!("/bg15x-lo-{token}"), format!("/bg15x-ln-{token}"));
        let id = page(app, &owned, &cookies, &title, &old).await;
        let link = || async {
            trovato_kernel::models::UrlAlias::canonical_urls_for_ids(
                &app.db,
                &[id.to_string()],
                &[LIVE_STAGE_ID, stage],
                "en",
            )
            .await
            .remove(&id.to_string())
            .expect("a link")
        };
        switch(app, &cookies, stage).await;
        set_alias(app, &cookies, id, &new).await;
        assert!(link().await.ends_with(&new), "{}", link().await);
        set_alias(app, &cookies, id, "").await;
        assert!(
            link().await.ends_with(&format!("/item/{id}")),
            "{}",
            link().await
        );
        let live = trovato_kernel::models::UrlAlias::canonical_urls_for_ids(
            &app.db,
            &[id.to_string()],
            &[LIVE_STAGE_ID],
            "en",
        )
        .await;
        assert!(live[&id.to_string()].ends_with(&old), "Live's link");
    });
}

/// From a stage, the alias screen deletes no item's Live address, and a
/// session stage that is gone refuses its writes rather than writing Live.
#[test]
fn the_alias_screen_deletes_no_live_address_from_a_stage() {
    run_test(async {
        let app = shared_app().await;
        let owned = Owned::new(app);
        let cookies = admin(app, "bg15x_screen").await;
        let stage = owned.stage(app).await;
        let token = unique();
        let title = format!("BG15x screen {token}");
        let address = format!("/bg15x-sc-{token}");
        let id = page(app, &owned, &cookies, &title, &address).await;
        let row: Uuid =
            sqlx::query_scalar("SELECT id FROM url_alias WHERE item_id = $1 AND stage_id = $2")
                .bind(id)
                .bind(LIVE_STAGE_ID)
                .fetch_one(&app.db)
                .await
                .unwrap();
        let delete = format!("/admin/structure/aliases/{row}/delete");
        let still_there = || async {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM url_alias WHERE id = $1")
                .bind(row)
                .fetch_one(&app.db)
                .await
                .unwrap()
        };

        switch(app, &cookies, stage).await;
        let response = submit_form(app, &cookies, &delete, &delete, "confirm=1").await;
        assert_ne!(
            response.status(),
            StatusCode::SEE_OTHER,
            "refused in a stage"
        );
        assert_eq!(still_there().await, 1);

        // The session's stage goes; the screen writes nothing on Live for it.
        let gone = owned.stage(app).await;
        switch(app, &cookies, gone).await;
        sqlx::query("DELETE FROM category_tag WHERE id = $1 AND category_id = 'stages'")
            .bind(gone)
            .execute(&app.db)
            .await
            .expect("the stage goes");
        let edit_form = format!("/admin/structure/aliases/{row}/edit");
        let response = submit_form(
            app,
            &cookies,
            &edit_form,
            &edit_form,
            &format!(
                "source={}&alias={}&language=en",
                urlencoding::encode(&format!("/item/{id}")),
                urlencoding::encode(&format!("/bg15x-sc2-{token}"))
            ),
        )
        .await;
        assert_ne!(
            response.status(),
            StatusCode::SEE_OTHER,
            "refused, stage gone"
        );
        let stored: String = sqlx::query_scalar("SELECT alias FROM url_alias WHERE id = $1")
            .bind(row)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(stored, address, "Live's is unchanged");
    });
}

/// The content type the pathauto test owns, and the lock on it: its pattern
/// and its row are this test's, across processes.
const AUTO_TYPE: &str = "bg15x_auto_page";
static AUTO: common::SiteLock = common::SiteLock::new("bg15x_auto_page");

/// A Live save of an item whose type has a pattern never takes the stage's
/// row of its address to Live: pathauto rewrites the item's own stage only.
#[test]
fn pathauto_never_takes_a_stage_address_to_live() {
    run_test(async {
        let app = shared_app().await;
        auto_type(app).await;
        let (name, _) = common::owned_login(app, "bg15x_auto", true).await;
        let author = common::user_id_of(app, &name).await;
        let owned = Owned::new(app);
        let stage = owned.stage(app).await;
        let token = unique();
        // A Live item with no address of its own yet.
        let id = owned.item(Uuid::now_v7());
        sqlx::query(
            "INSERT INTO item (id, type, title, status, author_id, created, changed, fields, language) \
             VALUES ($1, $2, $3, 1, $4, 1, 1, '{}'::jsonb, 'en')",
        )
        .bind(id)
        .bind(AUTO_TYPE)
        .bind(format!("BG15x auto {token}"))
        .bind(author)
        .execute(&app.db)
        .await
        .expect("an item");
        let user = trovato_kernel::tap::UserContext::administrator(
            author,
            vec!["administer site".to_string()],
        );
        let staged = format!("/bg15x-auto-staged-{token}");
        let edit = |title: Option<String>| trovato_kernel::models::item::UpdateItem {
            author_id: None,
            created: None,
            stage_id: None,
            title,
            status: None,
            promote: None,
            sticky: None,
            fields: None,
            log: None,
        };
        app.state
            .items()
            .update_addressed(
                id,
                edit(None),
                None,
                Some(stage),
                trovato_kernel::content::item_alias::AliasWrite::Set(staged.clone()),
                &user,
            )
            .await
            .expect("the stage's address");
        app.state
            .items()
            .update(id, edit(Some(format!("BG15x auto renamed {token}"))), &user)
            .await
            .expect("a Live save");

        assert_eq!(rows_on(app, id, stage).await, vec![staged.clone()]);
        assert!(
            !rows_on(app, id, LIVE_STAGE_ID).await.contains(&staged),
            "the stage's address is not Live's"
        );
    });
}

/// The pathauto fixture type, `bg15x-auto/[title]`, for the test holding
/// [`AUTO`]. It sets the pattern on the default site only and puts that
/// site's patterns back as they were when the test ends: the row goes when
/// the test made it.
async fn auto_type(app: &TestApp) {
    AUTO.hold().await;
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, $1, 'BG15x pathauto fixture', true, 'Title', 'core', '{}'::jsonb) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(AUTO_TYPE)
    .execute(&app.db)
    .await
    .expect("seed the type");
    let tenant = trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
    let before: Option<serde_json::Value> = sqlx::query_scalar(
        "SELECT value FROM site_config WHERE tenant_id = $1 AND key = 'pathauto_patterns'",
    )
    .bind(tenant)
    .fetch_optional(&app.db)
    .await
    .expect("read the patterns");
    sqlx::query(
        "INSERT INTO site_config (tenant_id, key, value) VALUES ($1, 'pathauto_patterns', $2) \
         ON CONFLICT (tenant_id, key) DO UPDATE SET value = site_config.value || EXCLUDED.value",
    )
    .bind(tenant)
    .bind(serde_json::json!({ AUTO_TYPE: "bg15x-auto/[title]" }))
    .execute(&app.db)
    .await
    .expect("set the pattern");
    let db = app.db.clone();
    common::defer_cleanup(move || async move {
        match before {
            Some(value) => sqlx::query(
                "UPDATE site_config SET value = $2 WHERE tenant_id = $1 AND key = 'pathauto_patterns'",
            )
            .bind(tenant)
            .bind(value)
            .execute(&db)
            .await
            .ok(),
            None => sqlx::query(
                "DELETE FROM site_config WHERE tenant_id = $1 AND key = 'pathauto_patterns'",
            )
            .bind(tenant)
            .execute(&db)
            .await
            .ok(),
        };
        sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(AUTO_TYPE)
            .execute(&db)
            .await
            .ok();
    });
}

/// A Live save that follows the type's pattern records the address it ends
/// at; a revert to it restores that address, and a revert to a revision that
/// recorded none keeps the current address, the pattern not applied either.
#[test]
fn a_pattern_address_is_the_revisions_value() {
    run_test(async {
        let app = shared_app().await;
        auto_type(app).await;
        let (name, _) = common::owned_login(app, "bg15x_auto_rev", true).await;
        let author = common::user_id_of(app, &name).await;
        let owned = Owned::new(app);
        let token = unique();
        let user = trovato_kernel::tap::UserContext::administrator(
            author,
            vec!["administer site".to_string()],
        );
        let item = app
            .state
            .items()
            .create(
                trovato_kernel::models::item::CreateItem {
                    item_type: AUTO_TYPE.to_string(),
                    title: format!("BG15x pattern {token}"),
                    author_id: author,
                    status: Some(1),
                    promote: None,
                    sticky: None,
                    fields: Some(serde_json::json!({})),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: None,
                },
                &user,
            )
            .await
            .expect("a patterned item");
        let id = owned.item(item.id);
        let first = format!("/bg15x-auto/bg15x-pattern-{token}");
        assert_eq!(rows_on(app, id, LIVE_STAGE_ID).await, vec![first.clone()]);
        assert_eq!(current_alias(app, id).await, Some(first.clone()));
        let first_revision: Uuid =
            sqlx::query_scalar("SELECT current_revision_id FROM item WHERE id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap();

        let title = |t: &str| trovato_kernel::models::item::UpdateItem {
            author_id: None,
            created: None,
            stage_id: None,
            title: Some(t.to_string()),
            status: None,
            promote: None,
            sticky: None,
            fields: None,
            log: None,
        };
        app.state
            .items()
            .update(id, title(&format!("BG15x renamed {token}")), &user)
            .await
            .expect("a Live save");
        let second = format!("/bg15x-auto/bg15x-renamed-{token}");
        assert_eq!(rows_on(app, id, LIVE_STAGE_ID).await, vec![second.clone()]);
        assert_eq!(
            current_alias(app, id).await,
            Some(second.clone()),
            "the save records the address the pattern gave it"
        );

        app.state
            .items()
            .revert_to_revision(id, first_revision, &user)
            .await
            .expect("revert");
        assert_eq!(rows_on(app, id, LIVE_STAGE_ID).await, vec![first.clone()]);
        assert_eq!(current_alias(app, id).await, Some(first.clone()));

        // A revision of the item as one saved before addresses were recorded.
        let unrecorded = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, created, log) \
             VALUES ($1, $2, $3, $4, 1, '{}'::jsonb, 2, 'unrecorded')",
        )
        .bind(unrecorded)
        .bind(id)
        .bind(author)
        .bind(format!("BG15x old title {token}"))
        .execute(&app.db)
        .await
        .expect("an unrecorded revision");
        app.state
            .items()
            .revert_to_revision(id, unrecorded, &user)
            .await
            .expect("revert to the unrecorded revision");
        assert_eq!(
            rows_on(app, id, LIVE_STAGE_ID).await,
            vec![first.clone()],
            "the current address is kept"
        );
    });
}

/// The moderated fixture type the draft test owns.
const MODERATED_TYPE: &str = "bg15x_moderated";
static MODERATED: common::SiteLock = common::SiteLock::new("bg15x_moderated");

/// A draft ahead of the published revision writes its address with the
/// draft, in one transaction: a taken address saves neither.
#[test]
fn a_drafts_address_is_written_with_the_draft() {
    run_test(async {
        let app = shared_app().await;
        MODERATED.hold().await;
        let settings = serde_json::json!({ "fields": [], "moderation": true });
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
             VALUES ($1, $1, 'BG15x moderated fixture', true, 'Title', 'core', $2) \
             ON CONFLICT (type) DO NOTHING",
        )
        .bind(MODERATED_TYPE)
        .bind(&settings)
        .execute(&app.db)
        .await
        .expect("seed the type");
        app.state
            .content_types()
            .replace(MODERATED_TYPE, MODERATED_TYPE, None, settings)
            .await
            .ok();
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item_type WHERE type = $1")
                .bind(MODERATED_TYPE)
                .execute(&db)
                .await
                .ok();
        });
        let (name, cookies) = common::owned_login(app, "bg15x_draft", true).await;
        let author = common::user_id_of(app, &name).await;
        let owned = Owned::new(app);
        let token = unique();
        let other = page(
            app,
            &owned,
            &cookies,
            &format!("BG15x draft other {token}"),
            &format!("/bg15x-dt-{token}"),
        )
        .await;
        let user = trovato_kernel::tap::UserContext::administrator(
            author,
            vec!["administer site".to_string()],
        );
        let item = app
            .state
            .items()
            .create_moderated(
                trovato_kernel::models::item::CreateItem {
                    item_type: MODERATED_TYPE.to_string(),
                    title: format!("BG15x draft {token}"),
                    author_id: author,
                    status: None,
                    promote: None,
                    sticky: None,
                    fields: Some(serde_json::json!({})),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: None,
                },
                None,
                Some("published"),
                &user,
            )
            .await
            .expect("a published item");
        let id = owned.item(item.id);
        let revisions = || async {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM item_revision WHERE item_id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap()
        };
        let draft = |alias: String| {
            app.state.items().update_addressed(
                id,
                trovato_kernel::models::item::UpdateItem {
                    author_id: None,
                    created: None,
                    stage_id: None,
                    title: Some(format!("BG15x draft edit {token}")),
                    status: None,
                    promote: None,
                    sticky: None,
                    fields: None,
                    log: None,
                },
                Some("draft"),
                None,
                trovato_kernel::content::item_alias::AliasWrite::Set(alias),
                &user,
            )
        };

        let before = revisions().await;
        let taken = rows_on(app, other, LIVE_STAGE_ID).await.remove(0);
        draft(taken).await.expect_err("a taken address is refused");
        assert_eq!(revisions().await, before, "no draft was saved");
        assert!(rows_on(app, id, LIVE_STAGE_ID).await.is_empty());

        let address = format!("/bg15x-dr-{token}");
        draft(address.clone()).await.expect("a draft");
        assert_eq!(revisions().await, before + 1);
        assert_eq!(rows_on(app, id, LIVE_STAGE_ID).await, vec![address.clone()]);
        let recorded: Option<String> = sqlx::query_scalar(
            "SELECT alias FROM item_revision WHERE item_id = $1 ORDER BY id DESC LIMIT 1",
        )
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(recorded, Some(address), "the draft records its address");
    });
}
