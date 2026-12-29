#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B378: no plugin answer and no "own content" permission lets a visitor with
//! no session edit or delete an item, whatever author the item carries.
//!
//! The anonymous visitor's id is the nil UUID, and an item written by config
//! import carries the nil UUID as its author. A plugin rule of the natural
//! form "an author may edit their own item" (`author_id == user_id`) therefore
//! matched the anonymous visitor on every imported item, and the kernel
//! honoured the Grant without asking whether the user was signed in. The role
//! fallback had the same hole: the anonymous visitor "owned" every nil
//! authored item, so `edit own content` on the anonymous role applied to all
//! of them.
//!
//! The fixture `test_item_grant` answers Grant on its own types only:
//! `test_grant_own` to the item's author for any operation, `test_grant_edit`
//! for `edit` to everyone, `test_grant_view` for `view` to everyone (the
//! explicit unpublished grant, which since B411 is what opens a draft), and
//! `test_edit_denied` for `edit` to everyone, the type `test_item_deny` denies
//! edit on. Both fixtures are loaded by this binary's app alone.
//!
//! Every item, user and role grant a test makes is removed when it ends, and
//! the cleanup checks that none is left.
//!
//! Requires Postgres, Redis and the fixtures' `.wasm` (built by
//! `scripts/ci-build-plugins.sh`).

mod common;

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, test_ip_for};
use trovato_kernel::models::role::well_known::ANONYMOUS_ROLE_ID;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{Item, Role};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const GRANT_PLUGIN: &str = "test_item_grant";
const DENY_PLUGIN: &str = "test_item_deny";

const OWN_TYPE: &str = "test_grant_own";
const EDIT_TYPE: &str = "test_grant_edit";
const VIEW_TYPE: &str = "test_grant_view";
const DENIED_TYPE: &str = "test_edit_denied";

/// Held while `test_item_deny` is enabled for an app to load it, by every
/// test binary that loads it (the value `edit_form_access_test` uses).
const DENY_FIXTURE_LOCK: i64 = 0x_B690_0000_0002;

/// The lock `common::boot_with_plugins_enabled` takes: `test_item_grant` is
/// enabled for a boot by `common::scanning_app` and `gather_access_columns_test`
/// through it, and each puts the plugin's status back as it found it.
const BOOT_PLUGIN_LOCK: i64 = common::plugin_turns::PLUGIN_BOOT_ADVISORY_KEY;

/// Held by the test that grants `edit own content` and `delete own content`
/// to the anonymous role, from the grant until its cleanup has taken it away
/// again, so two runs of that test in one process never overlap and one never
/// removes a grant the other still needs. It does not keep other tests from
/// seeing the grant: none of them depends on it, since the anonymous visitor
/// owns no item.
static ANONYMOUS_ROLE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app()))
            .join()
            .expect("anonymous write access app init thread panicked")
    })
}

/// Enable both fixtures, build an app that loads them, and disable them again
/// so no app built later loads them.
async fn build_app() -> TestApp {
    trovato_test_utils::env::load_dotenv();
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&database_url).await;
    let pool = sqlx::PgPool::connect(&database_url)
        .await
        .expect("connect for fixture setup");

    // The deny lock last: other binaries take it alone, or the boot lock alone,
    // so this order cannot deadlock with them.
    let mut lock = pool.begin().await.expect("begin fixture lock");
    for key in [BOOT_PLUGIN_LOCK, DENY_FIXTURE_LOCK] {
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(key)
            .execute(&mut *lock)
            .await
            .expect("take the fixture lock");
    }
    for plugin in [DENY_PLUGIN, GRANT_PLUGIN] {
        trovato_kernel::plugin::status::install_plugin(&pool, plugin, "1.0.0")
            .await
            .unwrap_or_else(|e| panic!("failed to install '{plugin}': {e:#}"));
        sqlx::query("UPDATE plugin_status SET status = 1 WHERE name = $1")
            .bind(plugin)
            .execute(&pool)
            .await
            .expect("enable the fixture plugin");
    }

    let app = TestApp::with_config(|config| {
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
    })
    .await;

    for plugin in [DENY_PLUGIN, GRANT_PLUGIN] {
        sqlx::query("UPDATE plugin_status SET status = 0 WHERE name = $1")
            .bind(plugin)
            .execute(&pool)
            .await
            .expect("disable the fixture plugin");
    }
    lock.commit().await.expect("release the fixture lock");
    pool.close().await;

    seed_types(&app).await;
    app
}

/// The fixture types, upserted through the type registry, which writes the
/// row and its cache entry. Permanent fixtures, as `test_edit_denied` is for
/// the other binaries that load `test_item_deny` (its label and description
/// here are theirs, so an upsert from either leaves the same row).
async fn seed_types(app: &TestApp) {
    let settings = serde_json::json!({ "fields": [], "title_label": "Title" });
    for (machine, label, description) in [
        (OWN_TYPE, "Grant own", "A B378 access fixture type"),
        (EDIT_TYPE, "Grant edit", "A B378 access fixture type"),
        (VIEW_TYPE, "Grant view", "A B378 access fixture type"),
        (
            DENIED_TYPE,
            "Edit denied",
            "Items a fixture plugin denies edit on",
        ),
    ] {
        app.state
            .content_types()
            .replace(machine, label, Some(description), settings.clone())
            .await
            .unwrap_or_else(|e| panic!("seed the fixture type {machine}: {e:#}"));
    }
}

/// What one test made, removed when it ends, with a check that nothing is
/// left.
#[derive(Default)]
struct Made {
    users: Vec<Uuid>,
    items: Vec<Uuid>,
}

fn track(app: &TestApp) -> Arc<Mutex<Made>> {
    let made = Arc::new(Mutex::new(Made::default()));
    let pool = app.db.clone();
    let to_remove = made.clone();
    common::defer_cleanup(move || async move {
        let (users, items) = {
            let m = to_remove.lock().unwrap();
            (m.users.clone(), m.items.clone())
        };
        sqlx::query("DELETE FROM item WHERE id = ANY($1)")
            .bind(&items)
            .execute(&pool)
            .await
            .expect("remove the items");
        sqlx::query("DELETE FROM users WHERE id = ANY($1)")
            .bind(&users)
            .execute(&pool)
            .await
            .expect("remove the users");
        let left: (i64, i64) = sqlx::query_as(
            "SELECT (SELECT count(*) FROM item WHERE id = ANY($1)), \
                    (SELECT count(*) FROM users WHERE id = ANY($2))",
        )
        .bind(&items)
        .bind(&users)
        .fetch_one(&pool)
        .await
        .expect("count leftovers");
        assert_eq!(left, (0, 0), "items and users left over");
    });
    made
}

/// A signed in user with no permissions of their own, and their cookies.
async fn signed_in(app: &TestApp, made: &Arc<Mutex<Made>>) -> (Uuid, String) {
    let (id, cookies) = common::user_holding(app, "b378", &[]).await;
    made.lock().unwrap().users.push(id);
    (id, cookies)
}

/// An item of `item_type` by `author` on Live, its title unique.
async fn item(
    app: &TestApp,
    made: &Arc<Mutex<Made>>,
    item_type: &str,
    author: Uuid,
    published: bool,
) -> Item {
    let id = Uuid::now_v7();
    let title = format!("b378 {item_type} {}", id.simple());
    sqlx::query(
        "INSERT INTO item (id, type, title, fields, status, author_id, stage_id, \
                           created, changed, language) \
         VALUES ($1, $2, $3, '{}'::jsonb, $4, $5, $6, $7, $7, 'en')",
    )
    .bind(id)
    .bind(item_type)
    .bind(&title)
    .bind(i16::from(published))
    .bind(author)
    .bind(LIVE_STAGE_ID)
    .bind(chrono::Utc::now().timestamp())
    .execute(&app.db)
    .await
    .expect("insert item");
    made.lock().unwrap().items.push(id);
    app.state
        .items()
        .load(id)
        .await
        .expect("load item")
        .expect("the item exists")
}

/// The item's stored title, or `None` when it is gone.
async fn stored_title(app: &TestApp, id: Uuid) -> Option<String> {
    sqlx::query_scalar("SELECT title FROM item WHERE id = $1")
        .bind(id)
        .fetch_optional(&app.db)
        .await
        .expect("read the item")
}

async fn may(app: &TestApp, item: &Item, op: &str, user: &UserContext) -> bool {
    app.state
        .items()
        .check_access(item, op, user)
        .await
        .expect("check access")
}

fn signed_in_context(id: Uuid) -> UserContext {
    UserContext::authenticated(id, Vec::new())
}

/// A session and the CSRF token its page carries, for the visitor holding
/// `cookies` (empty for a visitor with no session yet). A fresh token per
/// post: the header token is single use. The anonymous visitor reads it off
/// the account recovery page, a signed in user off the
/// item's own page.
async fn session_and_token(app: &TestApp, cookies: &str, ip: &str, id: Uuid) -> (String, String) {
    let page = if cookies.is_empty() {
        "/user/recover".to_string()
    } else {
        format!("/item/{id}")
    };
    let response = app
        .request_with_cookies(
            Request::get(page.as_str())
                .header("x-forwarded-for", ip)
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let set = common::extract_cookies(&response);
    let cookies = if set.is_empty() {
        cookies.to_string()
    } else {
        set
    };
    let bytes = axum::body::to_bytes(response.into_body(), 4_000_000)
        .await
        .unwrap();
    let html = String::from_utf8_lossy(&bytes);
    let marker = r#"<meta name="csrf-token" content=""#;
    let start = html
        .find(marker)
        .unwrap_or_else(|| panic!("a csrf-token meta tag on {page}: {html}"))
        + marker.len();
    let end = start + html[start..].find('"').unwrap();
    (cookies, html[start..end].to_string())
}

/// `POST /item/{id}/edit` with a JSON body setting `title`, as the visitor
/// holding `cookies`.
async fn post_edit(app: &TestApp, cookies: &str, ip: &str, id: Uuid, title: &str) -> StatusCode {
    let (cookies, token) = session_and_token(app, cookies, ip, id).await;
    let response = app
        .request_with_cookies(
            Request::post(format!("/item/{id}/edit"))
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-forwarded-for", ip)
                .header("x-csrf-token", token)
                .body(Body::from(
                    serde_json::json!({ "title": title }).to_string(),
                ))
                .unwrap(),
            &cookies,
        )
        .await;
    response.status()
}

/// `POST /item/{id}/delete` with the header token, as the visitor holding
/// `cookies`.
async fn post_delete(app: &TestApp, cookies: &str, ip: &str, id: Uuid) -> StatusCode {
    let (cookies, token) = session_and_token(app, cookies, ip, id).await;
    let response = app
        .request_with_cookies(
            Request::post(format!("/item/{id}/delete"))
                .header("x-forwarded-for", ip)
                .header("x-csrf-token", token)
                .body(Body::empty())
                .unwrap(),
            &cookies,
        )
        .await;
    response.status()
}

/// A unique address for an anonymous visitor, so no rate limit bucket is
/// shared with another test.
fn anonymous_ip() -> String {
    test_ip_for(&format!("b378-anon-{}", Uuid::now_v7().simple()))
}

/// The answers a refused anonymous write may get: 401 (sign in first) or 403.
/// Anything else, a server error or a redirect included, is not a refusal by
/// the access check.
fn refused_anonymous(status: StatusCode) -> bool {
    matches!(status, StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)
}

/// Anonymous edit and delete refused on `item`, through the routes and
/// through the access check, with the item unchanged in the database. The
/// routes go first, so a failure says whether an anonymous request saved.
async fn assert_anonymous_cannot_write(app: &TestApp, item: &Item, what: &str) {
    let ip = anonymous_ip();
    let edit = post_edit(app, "", &ip, item.id, "b378 anonymous rewrite").await;
    assert_eq!(
        stored_title(app, item.id).await.as_deref(),
        Some(item.title.as_str()),
        "{what}: an anonymous POST /item/{{id}}/edit answered {edit} and must not save"
    );
    assert!(
        refused_anonymous(edit),
        "{what}: an anonymous edit must be refused as unauthenticated or forbidden, got {edit}"
    );

    let delete = post_delete(app, "", &ip, item.id).await;
    assert_eq!(
        stored_title(app, item.id).await.as_deref(),
        Some(item.title.as_str()),
        "{what}: an anonymous POST /item/{{id}}/delete answered {delete} and must not delete"
    );
    assert!(
        refused_anonymous(delete),
        "{what}: an anonymous delete must be refused as unauthenticated or forbidden, got {delete}"
    );

    let anonymous = UserContext::anonymous();
    assert!(
        !may(app, item, "edit", &anonymous).await,
        "{what}: check_access must refuse an anonymous edit"
    );
    assert!(
        !may(app, item, "delete", &anonymous).await,
        "{what}: check_access must refuse an anonymous delete"
    );
}

/// A plugin granting "author may write their own item" grants the anonymous
/// visitor nothing on a config imported (nil author) item; the plugin's grant
/// to a real author still stands, through the check and the routes.
#[test]
fn an_own_item_grant_gives_the_anonymous_visitor_no_write_on_a_nil_authored_item() {
    run_test(async {
        let app = app();
        let made = track(app);
        let imported = item(app, &made, OWN_TYPE, Uuid::nil(), true).await;
        assert_anonymous_cannot_write(app, &imported, "nil authored, own grant").await;
    });
}

/// The same plugin on an item with a real author: the anonymous visitor is
/// refused, the author is allowed to edit and delete.
#[test]
fn an_own_item_grant_still_lets_the_real_author_write() {
    run_test(async {
        let app = app();
        let made = track(app);
        let (author, cookies) = signed_in(app, &made).await;
        let own = item(app, &made, OWN_TYPE, author, true).await;
        assert_anonymous_cannot_write(app, &own, "real author, own grant").await;

        let ctx = signed_in_context(author);
        assert!(may(app, &own, "edit", &ctx).await, "the author may edit");
        assert!(
            may(app, &own, "delete", &ctx).await,
            "the author may delete"
        );

        let ip = test_ip_for(&cookies);
        let title = format!("b378 author rewrite {}", Uuid::now_v7().simple());
        let edit = post_edit(app, &cookies, &ip, own.id, &title).await;
        assert!(edit.is_success(), "the author's edit saves, got {edit}");
        assert_eq!(stored_title(app, own.id).await, Some(title));

        let delete = post_delete(app, &cookies, &ip, own.id).await;
        assert!(
            delete.is_success(),
            "the author's delete runs, got {delete}"
        );
        assert_eq!(stored_title(app, own.id).await, None, "the item is gone");
    });
}

/// A plugin granting `edit` to everyone: the anonymous visitor is refused on
/// both kinds of item; a signed in user, with no permissions of their own and
/// not the author, is allowed: the kernel does not second guess a grant to a
/// signed in user.
#[test]
fn an_unconditional_edit_grant_is_ignored_for_the_anonymous_visitor_only() {
    run_test(async {
        let app = app();
        let made = track(app);
        let (author, _) = signed_in(app, &made).await;
        let (other, other_cookies) = signed_in(app, &made).await;
        let imported = item(app, &made, EDIT_TYPE, Uuid::nil(), true).await;
        let authored = item(app, &made, EDIT_TYPE, author, true).await;

        assert_anonymous_cannot_write(app, &imported, "nil authored, edit grant").await;
        assert_anonymous_cannot_write(app, &authored, "real author, edit grant").await;

        let ctx = signed_in_context(other);
        let ip = test_ip_for(&other_cookies);
        for it in [&imported, &authored] {
            assert!(
                may(app, it, "edit", &ctx).await,
                "a signed in user holds the plugin's edit grant"
            );
            let title = format!("b378 signed in rewrite {}", Uuid::now_v7().simple());
            let edit = post_edit(app, &other_cookies, &ip, it.id, &title).await;
            assert!(edit.is_success(), "the signed in edit saves, got {edit}");
            assert_eq!(stored_title(app, it.id).await, Some(title));
        }
    });
}

/// A plugin granting `view` keeps working for the anonymous visitor exactly
/// as before, on an unpublished item the published fast path does not open.
#[test]
fn a_view_grant_still_reaches_the_anonymous_visitor() {
    run_test(async {
        let app = app();
        let made = track(app);
        let (author, _) = signed_in(app, &made).await;
        let anonymous = UserContext::anonymous();
        for author_id in [Uuid::nil(), author] {
            let hidden = item(app, &made, VIEW_TYPE, author_id, false).await;
            assert!(
                may(app, &hidden, "view", &anonymous).await,
                "the plugin's view grant reaches the anonymous visitor"
            );
            let response = app
                .request(
                    Request::get(format!("/item/{}", hidden.id))
                        .header("x-forwarded-for", anonymous_ip())
                        .body(Body::empty())
                        .unwrap(),
                )
                .await;
            assert_eq!(
                response.status(),
                StatusCode::OK,
                "the anonymous visitor views the unpublished item the plugin grants"
            );
            assert!(
                !may(app, &hidden, "edit", &anonymous).await,
                "a view grant is not an edit grant"
            );
        }
    });
}

/// `edit own content` and `delete own content` on the anonymous role do not
/// make the anonymous visitor the author of a nil authored item.
#[test]
fn own_content_permissions_on_the_anonymous_role_reach_no_nil_authored_item() {
    run_test(async {
        common::hold_until_cleanup(ANONYMOUS_ROLE.lock().await);
        let app = app();
        let made = track(app);
        let imported = item(app, &made, "page", Uuid::nil(), true).await;

        let roles = Arc::clone(app.state.roles());
        let added: Vec<&str> = {
            let held = Role::get_permissions(&app.db, ANONYMOUS_ROLE_ID)
                .await
                .expect("read the anonymous role");
            ["edit own content", "delete own content"]
                .into_iter()
                .filter(|p| !held.iter().any(|h| h == p))
                .collect()
        };
        let pool = app.db.clone();
        let to_remove: Vec<String> = added.iter().map(|p| (*p).to_string()).collect();
        common::defer_cleanup(move || async move {
            for p in &to_remove {
                let _ = roles.remove_permission(ANONYMOUS_ROLE_ID, p).await;
            }
            let held = Role::get_permissions(&pool, ANONYMOUS_ROLE_ID)
                .await
                .expect("read the anonymous role");
            for p in &to_remove {
                assert!(
                    !held.contains(p),
                    "the anonymous role still holds the test's grant {p}"
                );
            }
        });
        for p in &added {
            app.state
                .roles()
                .add_permission(ANONYMOUS_ROLE_ID, p)
                .await
                .expect("grant the anonymous role");
        }
        common::settle_cache_generations().await;

        assert_anonymous_cannot_write(app, &imported, "anonymous role with own content").await;

        let mut anonymous = UserContext::anonymous();
        anonymous.permissions = Role::get_permissions(&app.db, ANONYMOUS_ROLE_ID)
            .await
            .expect("read the anonymous role");
        assert!(
            anonymous
                .permissions
                .iter()
                .any(|p| p == "edit own content"),
            "the anonymous role holds edit own content for this test"
        );
        assert!(
            !may(app, &imported, "edit", &anonymous).await,
            "edit own content must not reach a nil authored item for the anonymous visitor"
        );
        assert!(
            !may(app, &imported, "delete", &anonymous).await,
            "delete own content must not reach a nil authored item for the anonymous visitor"
        );
    });
}

/// A plugin's Deny wins over another plugin's Grant, for the anonymous
/// visitor and a signed in user alike.
#[test]
fn a_deny_still_wins_over_a_grant() {
    run_test(async {
        let app = app();
        let made = track(app);
        let (user, cookies) = signed_in(app, &made).await;
        let anonymous = UserContext::anonymous();
        let ctx = signed_in_context(user);
        for author_id in [Uuid::nil(), user] {
            let contested = item(app, &made, DENIED_TYPE, author_id, true).await;
            assert!(
                !may(app, &contested, "edit", &ctx).await,
                "Deny beats Grant for a signed in user"
            );
            assert!(
                !may(app, &contested, "edit", &anonymous).await,
                "Deny beats Grant for the anonymous visitor"
            );
            let edit = post_edit(
                app,
                &cookies,
                &test_ip_for(&cookies),
                contested.id,
                "b378 denied",
            )
            .await;
            assert_eq!(edit, StatusCode::FORBIDDEN, "the denied edit is refused");
            assert_eq!(
                stored_title(app, contested.id).await.as_deref(),
                Some(contested.title.as_str()),
                "the denied edit saved nothing"
            );
        }
    });
}
