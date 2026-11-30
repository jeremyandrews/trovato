#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A site's own `elements/comments.html`.
//!
//! The comment form moved onto the form pipeline (B83), and the thread context
//! lost `csrf_token` in exchange for a rendered `comment_form`. A site template
//! written before that, printing `{{ csrf_token }}` into a hidden `_csrf`
//! input, then failed to render for every viewer allowed to post, and the
//! kernel drew the thread as an empty string: signed in members lost the
//! comments and the form while anonymous readers, whose branch never touched
//! the token, still saw them. These tests hold the old contract for its
//! deprecation release, make a failed thread render visible to whoever can fix
//! it, and pin every variable the thread context documents.
//!
//! # Why this file has its own apps
//!
//! Each fixture under `crates/kernel/tests/fixtures/site-comment-templates/`
//! is a site template directory laid over the stock one, the way a site's
//! `TEMPLATES_DIR` entry is, and a template name resolves to one file per app.
//! So each fixture gets an app of its own.
//!
//! Requires Postgres + Redis; runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, extract_cookies, run_test};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const TYPE_SEED_LOCK: i64 = 0x_F405_0000_0342;
const ITEM_TYPE: &str = "comment_site_template_test";

/// The notice an administrator gets in place of a thread that failed.
const FAILED_NOTICE: &str =
    "comment template failed to render: elements/comments.html. See the site log.";

static LEGACY: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
static BROKEN: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
static CONTRACT: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// An app whose templates are the stock ones with the fixture directory
/// `fixture` laid over them.
fn app_with(
    cell: &'static std::sync::OnceLock<TestApp>,
    fixture: &'static str,
) -> &'static TestApp {
    cell.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let root = common::project_root();
                TestApp::with_config(|config| {
                    config.templates_dirs = vec![
                        root.join("templates"),
                        root.join("crates/kernel/tests/fixtures/site-comment-templates")
                            .join(fixture),
                    ];
                    config.database_max_connections = 10;
                })
                .await
            })
        })
        .join()
        .expect("site comment template app init thread panicked")
    })
}

/// The pre-B83 site template: `{{ csrf_token }}` in a hidden `_csrf` input.
fn legacy_app() -> &'static TestApp {
    app_with(&LEGACY, "legacy")
}

/// A site template that parses and then fails to render.
fn broken_app() -> &'static TestApp {
    app_with(&BROKEN, "broken")
}

/// A site template that prints every documented thread variable.
fn contract_app() -> &'static TestApp {
    app_with(&CONTRACT, "contract")
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

async fn ensure_item_type(app: &TestApp) {
    app.ensure_plugin_enabled("trovato_comments").await;

    let mut tx = app.db.begin().await.expect("begin type seed");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TYPE_SEED_LOCK)
        .execute(&mut *tx)
        .await
        .expect("take type seed lock");
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'Comment Site Template Test', 'Fixture type', true, 'Title', 'core', '{}'::jsonb) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(ITEM_TYPE)
    .execute(&mut *tx)
    .await
    .expect("seed item type");
    tx.commit().await.expect("commit type seed");

    app.state
        .content_types()
        .replace(
            ITEM_TYPE,
            "Comment Site Template Test",
            Some("Fixture type"),
            serde_json::json!({ "fields": [] }),
        )
        .await
        .ok();
}

async fn create_item(app: &TestApp) -> Uuid {
    app.state
        .items()
        .create(
            CreateItem {
                item_type: ITEM_TYPE.to_string(),
                title: format!("Site Template Comments {}", Uuid::now_v7().simple()),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("comment site template test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create item")
        .id
}

/// A signed in member holding `post comments`, and `skip comment approval` so
/// a posted comment is published whatever the shared default status is (see
/// `comment_frontend_test::commenter`).
async fn member(app: &TestApp) -> String {
    member_with(
        app,
        &["post comments", "access content", "skip comment approval"],
    )
    .await
}

/// A signed in account holding exactly `permissions`, through a role of its own.
async fn member_with(app: &TestApp, permissions: &[&str]) -> String {
    let name = format!("sitetpl_{}", Uuid::now_v7().simple());
    let cookies = app
        .create_and_login_user(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let user_id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(&name)
        .fetch_one(&app.db)
        .await
        .expect("find test user");

    let role_id =
        common::create_test_role(app, &format!("sitetpl_role_{}", Uuid::now_v7().simple())).await;
    for permission in permissions {
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2) \
             ON CONFLICT DO NOTHING",
        )
        .bind(role_id)
        .bind(permission)
        .execute(&app.db)
        .await
        .expect("grant permission");
    }
    sqlx::query("INSERT INTO user_roles (user_id, role_id) VALUES ($1, $2) ON CONFLICT DO NOTHING")
        .bind(user_id)
        .bind(role_id)
        .execute(&app.db)
        .await
        .expect("assign role");
    app.state.permissions().invalidate_all();
    cookies
}

async fn text_of(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).into_owned()
}

async fn item_page(app: &TestApp, cookies: &str, item_id: Uuid) -> String {
    let response = app
        .request_with_cookies(
            Request::get(format!("/item/{item_id}"))
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK, "GET /item/{item_id}");
    text_of(response).await
}

/// Post one published comment through the JSON API, as `comment-post.js`
/// does: the token from the page's meta tag, in the header.
async fn seed_comment(app: &TestApp, cookies: &str, item_id: Uuid, body: &str) {
    let response = app
        .request_with_cookies(Request::get("/").body(Body::empty()).unwrap(), cookies)
        .await;
    let fresh = extract_cookies(&response);
    let cookies = if fresh.is_empty() {
        cookies.to_string()
    } else {
        fresh
    };
    let html = text_of(response).await;
    let marker = "name=\"csrf-token\" content=\"";
    let start = html.find(marker).expect("csrf meta tag") + marker.len();
    let token = html[start..].split('"').next().unwrap().to_string();

    let posted = app
        .request_with_cookies(
            Request::post(format!("/api/v1/item/{item_id}/comments"))
                .header("content-type", "application/json")
                .header("X-CSRF-Token", &token)
                .body(Body::from(serde_json::json!({ "body": body }).to_string()))
                .unwrap(),
            &cookies,
        )
        .await;
    assert_eq!(posted.status(), StatusCode::OK, "seed a comment over JSON");
}

/// The value of the hidden `_csrf` input the legacy template prints.
fn legacy_token(page: &str) -> String {
    let marker = "name=\"_csrf\" value=\"";
    let start = page
        .find(marker)
        .unwrap_or_else(|| panic!("the site form carries `_csrf`, page was:\n{page}"))
        + marker.len();
    page[start..].split('"').next().unwrap().to_string()
}

/// Post the legacy site form, form encoded, with `fields` as its body.
async fn post_form(
    app: &TestApp,
    cookies: &str,
    item_id: Uuid,
    fields: &str,
) -> axum::response::Response {
    app.request_with_cookies(
        Request::post(format!("/api/v1/item/{item_id}/comments"))
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(fields.to_string()))
            .unwrap(),
        cookies,
    )
    .await
}

fn location(response: &axum::response::Response) -> String {
    response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string()
}

async fn comments_with_body(app: &TestApp, item_id: Uuid, body: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM comment WHERE item_id = $1 AND body = $2")
        .bind(item_id)
        .bind(body)
        .fetch_one(&app.db)
        .await
        .expect("count comments")
}

// =============================================================================
// The pre-B83 contract, kept for one release
// =============================================================================

/// A signed in member sees a pre-B83 site template's thread and form. Before
/// this, `{{ csrf_token }}` was undefined, the render failed and the member saw
/// no comments at all.
#[test]
fn a_pre_b83_site_template_shows_its_thread_and_form_to_a_member() {
    run_test(async {
        let app = legacy_app();
        ensure_item_type(app).await;
        let item_id = create_item(app).await;
        let cookies = member(app).await;
        seed_comment(app, &cookies, item_id, "A remark the site theme draws").await;

        let page = item_page(app, &cookies, item_id).await;

        assert!(
            page.contains("class=\"site-comments\""),
            "the site's own thread must render, page was:\n{page}"
        );
        assert!(
            page.contains("A remark the site theme draws"),
            "the thread must hold its comments, page was:\n{page}"
        );
        assert!(
            page.contains("class=\"site-comment-form\""),
            "a member who may post gets the site's form, page was:\n{page}"
        );
        assert!(
            !legacy_token(&page).is_empty(),
            "`csrf_token` must hold a token"
        );
    });
}

/// The site form, posted as a browser posts it: form encoded, its token in
/// `_csrf`. It creates the comment, with the redirect the stock form gets.
#[test]
fn a_form_encoded_post_with_the_old_csrf_field_creates_the_comment() {
    run_test(async {
        let app = legacy_app();
        ensure_item_type(app).await;
        let item_id = create_item(app).await;
        let cookies = member(app).await;
        let page = item_page(app, &cookies, item_id).await;
        let token = legacy_token(&page);

        let body = "Posted through a pre-B83 site form";
        let response = post_form(
            app,
            &cookies,
            item_id,
            &format!(
                "_csrf={}&parent_id=&body={}",
                urlencoding::encode(&token),
                urlencoding::encode(body)
            ),
        )
        .await;

        assert_eq!(
            response.status(),
            StatusCode::SEE_OTHER,
            "the stock form's redirect"
        );
        let location = location(&response);
        assert!(
            location.contains("comment=posted"),
            "the redirect must say the comment was posted, was {location}"
        );
        assert_eq!(comments_with_body(app, item_id, body).await, 1);

        let page = item_page(app, &cookies, item_id).await;
        assert!(
            page.contains(body),
            "the new comment is in the thread, page was:\n{page}"
        );
    });
}

/// `_csrf` is checked exactly as `_token` is: a wrong value, a missing one and
/// a spent one are each refused, and nothing is written.
#[test]
fn the_old_csrf_field_is_refused_when_wrong_missing_or_spent() {
    run_test(async {
        let app = legacy_app();
        ensure_item_type(app).await;
        let item_id = create_item(app).await;
        let cookies = member(app).await;
        let page = item_page(app, &cookies, item_id).await;
        let token = legacy_token(&page);

        for (case, fields, body) in [
            (
                "a wrong token",
                format!("_csrf={}&parent_id=", "0".repeat(token.len())),
                "Refused: wrong token",
            ),
            (
                "an empty token",
                "_csrf=&parent_id=".to_string(),
                "Refused: empty token",
            ),
            ("no token", "parent_id=".to_string(), "Refused: no token"),
        ] {
            let response = post_form(
                app,
                &cookies,
                item_id,
                &format!("{fields}&body={}", urlencoding::encode(body)),
            )
            .await;
            assert_eq!(response.status(), StatusCode::SEE_OTHER, "{case}");
            let location = location(&response);
            assert!(
                location.contains("comment=error"),
                "{case} must be refused, redirect was {location}"
            );
            assert_eq!(
                comments_with_body(app, item_id, body).await,
                0,
                "{case} must write nothing"
            );
        }

        // The page's real token still works after the refusals (a wrong value
        // does not spend it), once.
        let first = "Accepted once";
        let response = post_form(
            app,
            &cookies,
            item_id,
            &format!(
                "_csrf={}&parent_id=&body={}",
                urlencoding::encode(&token),
                urlencoding::encode(first)
            ),
        )
        .await;
        assert!(location(&response).contains("comment=posted"));
        assert_eq!(comments_with_body(app, item_id, first).await, 1);

        let again = "Refused: spent token";
        let response = post_form(
            app,
            &cookies,
            item_id,
            &format!(
                "_csrf={}&parent_id=&body={}",
                urlencoding::encode(&token),
                urlencoding::encode(again)
            ),
        )
        .await;
        assert!(
            location(&response).contains("comment=error"),
            "a token is single use under either name"
        );
        assert_eq!(comments_with_body(app, item_id, again).await, 0);
    });
}

/// A post carrying `_token` is the pipeline's: a wrong `_token` is refused
/// even beside the page's real token in `_csrf`, and that token stays unspent.
#[test]
fn a_wrong_token_is_not_rescued_by_the_old_field() {
    run_test(async {
        let app = legacy_app();
        ensure_item_type(app).await;
        let item_id = create_item(app).await;
        let cookies = member(app).await;
        let page = item_page(app, &cookies, item_id).await;
        let token = legacy_token(&page);

        let body = "Refused: wrong _token beside a real _csrf";
        let response = post_form(
            app,
            &cookies,
            item_id,
            &format!(
                "_token={}&_csrf={}&parent_id=&body={}",
                "0".repeat(token.len()),
                urlencoding::encode(&token),
                urlencoding::encode(body)
            ),
        )
        .await;
        assert!(
            location(&response).contains("comment=error"),
            "a wrong `_token` must be refused whatever `_csrf` holds"
        );
        assert_eq!(comments_with_body(app, item_id, body).await, 0);

        // The refusal did not spend the page's token: posted alone, it works.
        let after = "Accepted after the refusal";
        let response = post_form(
            app,
            &cookies,
            item_id,
            &format!(
                "_csrf={}&parent_id=&body={}",
                urlencoding::encode(&token),
                urlencoding::encode(after)
            ),
        )
        .await;
        assert!(
            location(&response).contains("comment=posted"),
            "the token the refusal left alone must still post"
        );
        assert_eq!(comments_with_body(app, item_id, after).await, 1);
    });
}

/// `_csrf` beside a `_form_build_id` is the pipeline's own check with the
/// token renamed: the build id is recalled, not ignored. A build id that names
/// no saved state is refused even with a live token; the stock form's real
/// build id posts.
#[test]
fn the_old_csrf_field_beside_a_build_id_goes_through_the_pipeline() {
    run_test(async {
        let app = contract_app();
        ensure_item_type(app).await;
        let item_id = create_item(app).await;
        let cookies = member(app).await;
        seed_comment(app, &cookies, item_id, "Build id probe").await;
        let page = item_page(app, &cookies, item_id).await;
        let marker = "[csrf_token=";
        let start = page.find(marker).expect("csrf_token printed") + marker.len();
        let token = page[start..].split(']').next().unwrap().to_string();
        let build_id = common::form_build_id(&page, "comment_form");

        let refused = "Refused: a build id that names nothing";
        let response = post_form(
            app,
            &cookies,
            item_id,
            &format!(
                "_csrf={}&_form_build_id=no-such-build&parent_id=&body={}",
                urlencoding::encode(&token),
                urlencoding::encode(refused)
            ),
        )
        .await;
        assert_eq!(
            comments_with_body(app, item_id, refused).await,
            0,
            "a build id beside `_csrf` must be checked, not ignored"
        );
        assert!(
            !location(&response).contains("comment=posted"),
            "an unknown build id must not post"
        );

        // That check spent the token, as a `_token` post's would: a fresh page.
        let page = item_page(app, &cookies, item_id).await;
        let start = page.find(marker).expect("csrf_token printed") + marker.len();
        let token = page[start..].split(']').next().unwrap().to_string();
        let build_id_again = common::form_build_id(&page, "comment_form");
        assert_ne!(build_id, build_id_again, "each page builds its own form");

        let accepted = "Posted with _csrf and the real build id";
        let response = post_form(
            app,
            &cookies,
            item_id,
            &format!(
                "_csrf={}&_form_build_id={}&parent_id=&body={}",
                urlencoding::encode(&token),
                urlencoding::encode(&build_id_again),
                urlencoding::encode(accepted)
            ),
        )
        .await;
        assert!(
            location(&response).contains("comment=posted"),
            "the real build id posts under `_csrf`"
        );
        assert_eq!(comments_with_body(app, item_id, accepted).await, 1);
    });
}

/// The token in `csrf_token` is the one the stock form carries, not a second
/// one: whichever name posts it first spends it for both.
#[test]
fn csrf_token_is_the_pipeline_token_not_a_second_one() {
    run_test(async {
        let app = contract_app();
        ensure_item_type(app).await;
        let item_id = create_item(app).await;
        let cookies = member(app).await;
        seed_comment(app, &cookies, item_id, "Context probe").await;
        let page = item_page(app, &cookies, item_id).await;

        let marker = "[csrf_token=";
        let start = page.find(marker).expect("csrf_token printed") + marker.len();
        let alias = page[start..].split(']').next().unwrap();
        let fields = common::form_fields(&page, "comment_form");
        assert!(
            fields.starts_with(&format!("_token={}&", urlencoding::encode(alias))),
            "csrf_token must be the comment form's own `_token`, page was:\n{page}"
        );

        // Spent through the stock form's `_token`...
        let first = "Posted through the stock form";
        let response = post_form(
            app,
            &cookies,
            item_id,
            &format!("{fields}&parent_id=&body={}", urlencoding::encode(first)),
        )
        .await;
        assert!(location(&response).contains("comment=posted"));
        assert_eq!(comments_with_body(app, item_id, first).await, 1);

        // ...it is spent under `_csrf` too.
        let again = "Refused: spent through the other name";
        let response = post_form(
            app,
            &cookies,
            item_id,
            &format!(
                "_csrf={}&parent_id=&body={}",
                urlencoding::encode(alias),
                urlencoding::encode(again)
            ),
        )
        .await;
        assert!(
            location(&response).contains("comment=error"),
            "one token, spent once, under either name"
        );
        assert_eq!(comments_with_body(app, item_id, again).await, 0);
    });
}

// =============================================================================
// A thread that fails to render says so
// =============================================================================

/// Someone who can fix the site sees why the thread is missing.
#[test]
fn an_administrator_is_told_the_comment_template_failed() {
    run_test(async {
        let app = broken_app();
        ensure_item_type(app).await;
        let item_id = create_item(app).await;
        let name = format!("sitetpl_admin_{}", Uuid::now_v7().simple());
        let cookies = app
            .create_and_login_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;

        let page = item_page(app, &cookies, item_id).await;

        assert!(
            page.contains(FAILED_NOTICE),
            "an administrator must be told the thread failed, page was:\n{page}"
        );
    });
}

/// Holding `administer site` through a role is enough; the notice is not only
/// for the `is_admin` account.
#[test]
fn a_holder_of_administer_site_is_told_the_comment_template_failed() {
    run_test(async {
        let app = broken_app();
        ensure_item_type(app).await;
        let item_id = create_item(app).await;
        let cookies = member_with(app, &["access content", "administer site"]).await;

        let page = item_page(app, &cookies, item_id).await;

        assert!(
            page.contains(FAILED_NOTICE),
            "a holder of `administer site` must be told, page was:\n{page}"
        );
    });
}

/// Everyone else gets the page without the thread and without the notice.
#[test]
fn a_member_or_reader_sees_nothing_extra_when_the_comment_template_fails() {
    run_test(async {
        let app = broken_app();
        ensure_item_type(app).await;
        let item_id = create_item(app).await;
        let cookies = member(app).await;

        for (who, cookies) in [("a member", cookies.as_str()), ("an anonymous reader", "")] {
            let page = item_page(app, cookies, item_id).await;
            assert!(
                !page.contains("comment template failed"),
                "{who} must not see the notice, page was:\n{page}"
            );
            assert!(
                !page.contains("class=\"site-comments\""),
                "{who} gets no half rendered thread"
            );
        }
    });
}

// =============================================================================
// The documented thread context
// =============================================================================

/// Every variable the theming docs list for `elements/comments.html` is in
/// the context. Tera refuses to print a missing one, so removing a variable
/// fails the render and this test.
#[test]
fn the_thread_context_carries_every_documented_variable() {
    run_test(async {
        let app = contract_app();
        ensure_item_type(app).await;
        let item_id = create_item(app).await;
        let cookies = member(app).await;
        seed_comment(app, &cookies, item_id, "Context probe").await;

        let page = item_page(app, &cookies, item_id).await;

        assert!(
            page.contains("id=\"contract\""),
            "the contract template must render, page was:\n{page}"
        );
        for expected in [
            "[total=1]".to_string(),
            format!("[item_id={item_id}]"),
            "[comments_open=true]".to_string(),
            "[can_comment=true]".to_string(),
            "[can_reply=true]".to_string(),
            "[user_logged_in=true]".to_string(),
            "[current_path=".to_string(),
            "[comment_outcome=defined]".to_string(),
            "[comment_page=1]".to_string(),
            "[comment_pages=1]".to_string(),
            "[comment_form=<form".to_string(),
            "[csrf_token=".to_string(),
            "[comment.id=".to_string(),
            "[comment.depth=0]".to_string(),
            "[comment.created=".to_string(),
            "[comment.author_name=sitetpl_".to_string(),
            "[comment.author_url=defined]".to_string(),
            "[comment.subject=defined]".to_string(),
            "[comment.body_html=".to_string(),
            "[comment.can_edit=".to_string(),
            "[comment.can_delete=".to_string(),
        ] {
            assert!(
                page.contains(&expected),
                "the thread context must carry {expected}, page was:\n{page}"
            );
        }
        assert!(page.contains("Context probe"));
    });
}
