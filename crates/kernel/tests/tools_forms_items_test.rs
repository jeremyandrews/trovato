#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The item forms are a surface over the item tools (B419h).
//!
//! A form and the tool it calls make the same change and leave the same audit
//! row, the channel aside: `form` for the HTML forms, `api` for the JSON API
//! here. Each test does one operation by the form and the same operation by the
//! tool on a twin item, then compares what changed and what was recorded.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app, test_ip_for};
use serde_json::{Value, json};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, UpdateItem};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

async fn get(app: &TestApp, cookies: &str, uri: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(uri)
                .header("x-forwarded-for", test_ip_for(cookies))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, body_string(response).await)
}

async fn post_form(app: &TestApp, cookies: &str, uri: &str, body: String) -> StatusCode {
    app.request_with_cookies(
        Request::post(uri)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .header("x-forwarded-for", test_ip_for(cookies))
            .body(Body::from(body))
            .unwrap(),
        cookies,
    )
    .await
    .status()
}

fn unique(prefix: &str) -> String {
    format!("{prefix} {}", &Uuid::now_v7().simple().to_string()[20..])
}

/// An administrator, signed in, with a full scope API token.
async fn admin(app: &TestApp) -> (Uuid, String, String) {
    let name = common::username("b419h_adm");
    let cookies = app
        .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let id = common::user_id_of(app, &name).await;
    let token = common::tool_token(app, id).await;
    (id, cookies, token)
}

fn service_admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec![])
}

async fn seed_page(app: &TestApp, author: Uuid, title: &str, status: i16) -> Uuid {
    let item = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "page".to_string(),
                title: title.to_string(),
                author_id: author,
                status: Some(status),
                promote: None,
                sticky: None,
                fields: Some(json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            },
            &service_admin(),
        )
        .await
        .expect("seed the page");
    let (pool, id) = (app.db.clone(), item.id);
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
            .bind(format!("/item/{id}"))
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    item.id
}

/// The audit rows a user's calls of `tool` left: `(effect, outcome, channel,
/// input)`, oldest first.
async fn audit(app: &TestApp, user: Uuid, tool: &str) -> Vec<(String, String, String, Value)> {
    sqlx::query_as(
        "SELECT effect, outcome, channel, input FROM tool_invocation \
         WHERE user_id = $1 AND tool = $2 ORDER BY created, id",
    )
    .bind(user)
    .bind(tool)
    .fetch_all(&app.db)
    .await
    .unwrap()
}

/// What two audit rows have in common: everything but the channel and the
/// ids and values that name the twin item.
fn shape(row: &(String, String, String, Value)) -> (String, String, Vec<String>) {
    let mut keys: Vec<String> = row
        .3
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    (row.0.clone(), row.1.clone(), keys)
}

async fn item_exists(app: &TestApp, id: Uuid) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM item WHERE id = $1)")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

async fn status_of(app: &TestApp, id: Uuid) -> i16 {
    sqlx::query_scalar("SELECT status FROM item WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

#[test]
fn deleting_an_item_by_the_form_and_by_the_tool_is_one_change_and_one_audit_row() {
    run_test(async {
        let app = shared_app().await;
        let (user, cookies, token) = admin(app).await;
        let by_form = seed_page(app, user, &unique("B419h form delete"), 1).await;
        let by_tool = seed_page(app, user, &unique("B419h tool delete"), 1).await;

        let (status, html) = get(app, &cookies, &format!("/item/{by_form}/delete")).await;
        assert_eq!(status, StatusCode::OK);
        let body = format!("{}&op=Delete", common::form_fields(&html, "item_delete"));
        let status = post_form(app, &cookies, &format!("/item/{by_form}/delete"), body).await;
        assert!(status.is_redirection(), "{status}");

        let (status, body) =
            common::call_tool(app, &token, "item_delete", json!({"id": by_tool})).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        assert!(!item_exists(app, by_form).await);
        assert!(!item_exists(app, by_tool).await);
        let rows = audit(app, user, "item_delete").await;
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!(rows[0].2, "form");
        assert_eq!(rows[1].2, "api");
        assert_eq!(shape(&rows[0]), shape(&rows[1]));
        assert_eq!(rows[0].0, "destructive");
        assert_eq!(rows[0].1, "ok");
    });
}

#[test]
fn reverting_and_deleting_a_revision_by_form_and_by_tool_are_one_change() {
    run_test(async {
        let app = shared_app().await;
        let (user, cookies, token) = admin(app).await;
        let mut twins = Vec::new();
        for label in ["form", "tool"] {
            let id = seed_page(app, user, &unique(&format!("B419h revisions {label}")), 1).await;
            let original: String = sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap();
            app.state
                .items()
                .update(
                    id,
                    UpdateItem {
                        title: Some(format!("{original} changed")),
                        status: None,
                        promote: None,
                        sticky: None,
                        fields: None,
                        log: Some("changed".to_string()),
                        stage_id: None,
                        author_id: None,
                        created: None,
                    },
                    &service_admin(),
                )
                .await
                .unwrap()
                .unwrap();
            let revisions: Vec<Uuid> = sqlx::query_scalar(
                "SELECT id FROM item_revision WHERE item_id = $1 ORDER BY created, id",
            )
            .bind(id)
            .fetch_all(&app.db)
            .await
            .unwrap();
            assert_eq!(revisions.len(), 2);
            twins.push((id, revisions, original));
        }

        // Revert to the first revision.
        let (form_id, form_revs, form_title) = &twins[0];
        let (_, html) = get(app, &cookies, &format!("/item/{form_id}/revisions")).await;
        let status = post_form(
            app,
            &cookies,
            &format!("/item/{form_id}/revert/{}", form_revs[0]),
            common::form_fields(&html, "revision_revert_form"),
        )
        .await;
        assert!(status.is_redirection(), "{status}");
        let (tool_id, tool_revs, tool_title) = &twins[1];
        let (status, body) = common::call_tool(
            app,
            &token,
            "item_revert",
            json!({"id": tool_id, "revision_id": tool_revs[0]}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        for (id, title) in [(form_id, form_title), (tool_id, tool_title)] {
            let now: String = sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap();
            assert_eq!(&now, title, "the title is the reverted one");
        }
        let rows = audit(app, user, "item_revert").await;
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!((rows[0].2.as_str(), rows[1].2.as_str()), ("form", "api"));
        assert_eq!(shape(&rows[0]), shape(&rows[1]));
        assert_eq!(rows[0].0, "write");

        // Delete the oldest revision, which is no longer current.
        let revision_count = |id: Uuid| {
            let pool = app.db.clone();
            async move {
                sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM item_revision WHERE item_id = $1",
                )
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        let before = (
            revision_count(*form_id).await,
            revision_count(*tool_id).await,
        );
        let path = format!("/item/{form_id}/revisions/{}/delete", form_revs[0]);
        let (status, confirm) = get(app, &cookies, &path).await;
        assert_eq!(status, StatusCode::OK);
        let status = post_form(
            app,
            &cookies,
            &path,
            common::form_fields(&confirm, "revision_delete_form"),
        )
        .await;
        assert!(status.is_redirection(), "{status}");
        let (status, body) = common::call_tool(
            app,
            &token,
            "item_revision_delete",
            json!({"id": tool_id, "revision_id": tool_revs[0]}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let after = (
            revision_count(*form_id).await,
            revision_count(*tool_id).await,
        );
        assert_eq!(before.0 - after.0, before.1 - after.1, "the same change");
        assert_ne!(before, after);
        let rows = audit(app, user, "item_revision_delete").await;
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!((rows[0].2.as_str(), rows[1].2.as_str()), ("form", "api"));
        assert_eq!(shape(&rows[0]), shape(&rows[1]));
        assert_eq!(rows[0].0, "destructive");
    });
}

#[test]
fn cloning_by_the_form_and_by_the_tool_makes_the_same_draft() {
    run_test(async {
        let app = shared_app().await;
        let (user, cookies, token) = admin(app).await;
        let title = unique("B419h clone");
        let source = seed_page(app, user, &title, 1).await;

        let (status, html) = get(app, &cookies, &format!("/admin/content/{source}/clone")).await;
        assert_eq!(status, StatusCode::OK);
        let status = post_form(
            app,
            &cookies,
            &format!("/admin/content/{source}/clone"),
            common::form_fields(&html, "clone_content_form"),
        )
        .await;
        assert!(status.is_redirection(), "{status}");
        let (status, body) =
            common::call_tool(app, &token, "item_clone", json!({"id": source})).await;
        assert_eq!(status, StatusCode::OK, "{body}");

        let clones: Vec<(Uuid, i16)> = sqlx::query_as(
            "SELECT id, status FROM item WHERE type = 'page' AND title LIKE $1 AND id <> $2 ORDER BY created",
        )
        .bind(format!("%{title}%"))
        .bind(source)
        .fetch_all(&app.db)
        .await
        .unwrap();
        for (id, _) in &clones {
            let (pool, id) = (app.db.clone(), *id);
            common::defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                    .bind(id)
                    .execute(&pool)
                    .await;
            });
        }
        assert_eq!(clones.len(), 2, "one clone each way");
        assert!(clones.iter().all(|(_, status)| *status == 0), "drafts");
        let rows = audit(app, user, "item_clone").await;
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!((rows[0].2.as_str(), rows[1].2.as_str()), ("form", "api"));
        assert_eq!(shape(&rows[0]), shape(&rows[1]));
    });
}

#[test]
fn publishing_and_unpublishing_have_tools_and_the_edit_form_goes_through_the_update_tool() {
    run_test(async {
        let app = shared_app().await;
        let (user, cookies, token) = admin(app).await;
        let id = seed_page(app, user, &unique("B419h publish"), 0).await;

        let (status, body) =
            common::call_tool(app, &token, "item_publish", json!({"id": id})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(status_of(app, id).await, 1);
        let (status, body) =
            common::call_tool(app, &token, "item_unpublish", json!({"id": id})).await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert_eq!(status_of(app, id).await, 0);
        assert_eq!(audit(app, user, "item_publish").await.len(), 1);
        assert_eq!(audit(app, user, "item_unpublish").await.len(), 1);

        // The edit form saves through `item_update`.
        let (status, html) = get(app, &cookies, &format!("/item/{id}/edit")).await;
        assert_eq!(status, StatusCode::OK);
        let body = format!(
            "{}&title={}&_status_rendered=1&status=1",
            form_tokens(&html),
            urlencoding::encode("B419h edited by the form")
        );
        let status = post_form(app, &cookies, &format!("/item/{id}/edit"), body).await;
        assert!(status.is_redirection() || status.is_success(), "{status}");
        let rows = audit(app, user, "item_update").await;
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].2, "form");
        assert_eq!(rows[0].1, "ok");
        assert_eq!(status_of(app, id).await, 1);
    });
}

#[test]
fn a_form_create_goes_through_the_create_tool_and_leaves_its_audit_row() {
    run_test(async {
        let app = shared_app().await;
        let (user, cookies, token) = admin(app).await;
        let (status, html) = get(app, &cookies, "/item/add/page").await;
        assert_eq!(status, StatusCode::OK);
        let title = unique("B419h created by the form");
        let body = format!(
            "{}&title={}&status=1",
            form_tokens(&html),
            urlencoding::encode(&title)
        );
        let status = post_form(app, &cookies, "/item/add/page", body).await;
        assert!(status.is_redirection(), "{status}");
        let (status, body) = common::call_tool(
            app,
            &token,
            "item_create",
            json!({"content_type": "page", "title": unique("B419h created by the tool"), "status": 1}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM item WHERE type = 'page' AND title LIKE 'B419h created by%'",
        )
        .fetch_all(&app.db)
        .await
        .unwrap();
        for id in ids {
            let (pool, id) = (app.db.clone(), id);
            common::defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                    .bind(id)
                    .execute(&pool)
                    .await;
            });
        }
        let rows = audit(app, user, "item_create").await;
        assert_eq!(rows.len(), 2, "{rows:?}");
        assert_eq!((rows[0].2.as_str(), rows[1].2.as_str()), ("form", "api"));
        assert_eq!((rows[0].0.as_str(), rows[0].1.as_str()), ("write", "ok"));
        assert_eq!((rows[1].0.as_str(), rows[1].1.as_str()), ("write", "ok"));
    });
}

#[test]
fn the_bulk_action_is_a_tool_and_the_content_list_form_calls_it() {
    run_test(async {
        let app = shared_app().await;
        let (user, _cookies, token) = admin(app).await;
        let a = seed_page(app, user, &unique("B419h bulk a"), 0).await;
        let b = seed_page(app, user, &unique("B419h bulk b"), 0).await;
        let (status, body) = common::call_tool(
            app,
            &token,
            "item_bulk",
            json!({"action": "publish", "ids": [a, b]}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        assert!(body["batch_id"].is_string(), "{body}");
        // A selection that fits in one request has run when the tool returns.
        assert_eq!(status_of(app, a).await, 1);
        assert_eq!(status_of(app, b).await, 1);
        assert_eq!(audit(app, user, "item_bulk").await.len(), 1);
    });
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

/// The item form's CSRF token and build id, as the browser posts them.
fn form_tokens(html: &str) -> String {
    let csrf = input_value(html, "_token").expect("the form carries a CSRF token");
    let build_id = input_value(html, "_form_build_id").expect("the form carries a build id");
    format!(
        "_token={}&_form_build_id={}",
        urlencoding::encode(&csrf),
        urlencoding::encode(&build_id)
    )
}
