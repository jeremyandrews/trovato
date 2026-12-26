#![allow(clippy::unwrap_used, clippy::expect_used)]
//! An account's display name (B311): an optional name, separate from the
//! login name, shown to readers wherever the site names a person.
//!
//! Before this, every reader-facing place that named a person (an item
//! byline, a comment, a feed entry, "Logged in as") read `users.name`
//! directly, so an account's only name was also the name it logged in with.
//! Now each of those reads `User::shown_name` (or the matching SQL
//! expression): the display name, trimmed, when set, else the login name.
//! The login name never changes meaning: sign in, uniqueness checks and
//! `/user/<id>` style paths still use `name`.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app, user_holding};
use tower::ServiceExt;
use trovato_kernel::gather::types::{
    GatherQuery, QueryDefinition, QueryDisplay, QuerySort, SortDirection,
};
use trovato_kernel::import::import;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateComment, CreateItem, User};
use trovato_kernel::routes::feed::build_feed_router;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const TYPE_SEED_LOCK: i64 = 0x_B311_0000_0001;
const ITEM_TYPE: &str = "b311_display_name_test";

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

async fn ensure_item_type(app: &TestApp) {
    let mut tx = app.db.begin().await.expect("begin type seed");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TYPE_SEED_LOCK)
        .execute(&mut *tx)
        .await
        .expect("take type seed lock");

    let settings = serde_json::json!({ "fields": [] });
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'B311 Display Name Test', 'Fixture type', true, 'Title', 'core', $2) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(ITEM_TYPE)
    .bind(&settings)
    .execute(&mut *tx)
    .await
    .expect("seed item type");
    tx.commit().await.expect("commit type seed");

    app.state
        .content_types()
        .replace(
            ITEM_TYPE,
            "B311 Display Name Test",
            Some("Fixture type"),
            settings,
        )
        .await
        .ok();
}

/// Set `display_name` for an account made by `user_holding`/`create_test_user`.
async fn set_display_name(app: &TestApp, user_id: Uuid, display_name: &str) {
    sqlx::query("UPDATE users SET display_name = $1 WHERE id = $2")
        .bind(display_name)
        .bind(user_id)
        .execute(&app.db)
        .await
        .expect("set display name");
}

/// A published item by `author_id`, removed when the test ends.
async fn item_by(app: &TestApp, author_id: Uuid, title: &str) -> Uuid {
    ensure_item_type(app).await;
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: ITEM_TYPE.to_string(),
                title: title.to_string(),
                author_id,
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            },
            &admin(),
        )
        .await
        .expect("create item")
        .id;
    let pool = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM comment WHERE item_id = $1")
            .bind(id)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM url_alias WHERE source = $1")
            .bind(format!("/item/{id}"))
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    id
}

async fn get(app: &TestApp, cookies: &str, path: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    (
        status,
        String::from_utf8_lossy(&bytes).replace("&#x2F;", "/"),
    )
}

// ─── Item byline ─────────────────────────────────────────────────────────────

#[test]
fn the_item_byline_shows_the_display_name_when_set() {
    run_test(async {
        let app = shared_app().await;
        let (author_id, _) = user_holding(app, "b311item", &[]).await;
        set_display_name(app, author_id, "Jamie Reader").await;
        let id = item_by(app, author_id, "B311 item byline").await;

        let (status, html) = get(app, "", &format!("/item/{id}")).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(
            html.contains("item__author\">by Jamie Reader<"),
            "the display name should show on the byline: {html}"
        );
    });
}

#[test]
fn the_item_byline_shows_the_login_name_when_no_display_name_is_set() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("b311itemplain");
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let author_id = common::user_id_of(app, &name).await;
        let id = item_by(app, author_id, "B311 item byline plain").await;

        let (status, html) = get(app, "", &format!("/item/{id}")).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(
            html.contains(&format!("item__author\">by {name}<")),
            "with no display name set, the login name shows exactly as before: {html}"
        );
    });
}

// ─── Comment author ──────────────────────────────────────────────────────────

async fn comment(app: &TestApp, item_id: Uuid, author: Uuid, body: &str) -> Uuid {
    app.state
        .comments()
        .create(
            CreateComment {
                item_id,
                parent_id: None,
                author_id: author,
                subject: None,
                body: body.to_string(),
                body_format: Some("plain_text".to_string()),
                status: Some(1),
            },
            &admin(),
        )
        .await
        .expect("create comment")
        .id
}

#[test]
fn a_comment_author_shows_the_display_name_when_set() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;
        let (author_id, _) = user_holding(app, "b311comment", &[]).await;
        set_display_name(app, author_id, "Commenting Casey").await;
        let item_id = item_by(app, Uuid::nil(), "B311 comment author").await;
        comment(app, item_id, author_id, "A comment with a display name").await;

        let (status, html) = get(app, "", &format!("/item/{item_id}")).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(
            html.contains("comment__author\">Commenting Casey<"),
            "the comment byline should show the display name: {html}"
        );
    });
}

#[test]
fn a_comment_author_shows_the_login_name_when_no_display_name_is_set() {
    run_test(async {
        let app = shared_app().await;
        app.ensure_plugin_enabled("trovato_comments").await;
        let name = common::username("b311commentplain");
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let author_id = common::user_id_of(app, &name).await;
        let item_id = item_by(app, Uuid::nil(), "B311 comment author plain").await;
        comment(app, item_id, author_id, "A comment with no display name").await;

        let (status, html) = get(app, "", &format!("/item/{item_id}")).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(
            html.contains(&format!("comment__author\">{name}<")),
            "with no display name set, the login name shows exactly as before: {html}"
        );
    });
}

// ─── Feed (RSS and Atom) author ──────────────────────────────────────────────

fn feed_query(query_id: &str, path: &str) -> GatherQuery {
    GatherQuery {
        query_id: query_id.to_string(),
        label: "B311 Feed Test Query".to_string(),
        description: Some("Items for the display name feed test".to_string()),
        definition: QueryDefinition {
            base_table: "item".to_string(),
            item_type: Some(ITEM_TYPE.to_string()),
            sorts: vec![QuerySort {
                as_listed: false,
                table_alias: None,
                field: "created".to_string(),
                direction: SortDirection::Desc,
                nulls: None,
            }],
            ..Default::default()
        },
        display: QueryDisplay {
            items_per_page: Some(10),
            feed: Some(
                serde_json::from_value(serde_json::json!({
                    "path": path,
                    "title": "B311 Feed Test",
                    "description": "What the feed is about",
                    "items": 20,
                }))
                .expect("feed config"),
            ),
            ..Default::default()
        },
        plugin: "core".to_string(),
        created: 0,
        changed: 0,
    }
}

async fn register(app: &TestApp, query: &GatherQuery) {
    app.state
        .gather()
        .register_query(query.clone())
        .await
        .expect("register gather query");
}

async fn unregister(app: &TestApp, query: &GatherQuery) {
    sqlx::query("DELETE FROM gather_query WHERE query_id = $1")
        .bind(&query.query_id)
        .execute(&app.db)
        .await
        .expect("clean up gather query");
}

async fn feed_router(app: &TestApp, query: &GatherQuery) -> axum::Router {
    let redis_url = trovato_test_utils::env::redis_url();
    let session_layer = trovato_kernel::session::create_session_layer(
        &redis_url,
        tower_sessions::cookie::SameSite::Strict,
        trovato_kernel::session::CookieSecure::Always,
    )
    .await
    .expect("create session layer");

    build_feed_router(std::slice::from_ref(query))
        .with_state(app.state.clone())
        .layer(session_layer)
}

async fn fetch_feed(app: &TestApp, query: &GatherQuery, path: &str) -> (StatusCode, String) {
    let response = feed_router(app, query)
        .await
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .expect("serve feed");
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

fn atom_of(path: &str) -> String {
    path.replace(".xml", ".atom")
}

#[test]
fn the_feed_author_uses_the_display_name_when_set_in_rss_and_atom() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let (author_id, _) = user_holding(app, "b311feed", &[]).await;
        set_display_name(app, author_id, "Feed Writer").await;

        let stamp = Uuid::now_v7().simple().to_string();
        let path = format!("/rss/b311-feed-{stamp}.xml");
        let mut query = feed_query(&format!("b311_feed_{stamp}"), &path);
        query.definition.filters.push(
            serde_json::from_value(serde_json::json!({
                "field": "title",
                "operator": "contains",
                "value": &stamp[8..],
            }))
            .expect("title filter"),
        );

        let item_id = item_by(app, author_id, &format!("B311 feed item {stamp}")).await;

        register(app, &query).await;
        let (status, rss) = fetch_feed(app, &query, &path).await;
        assert_eq!(status, StatusCode::OK, "{rss}");
        assert!(
            rss.contains("<dc:creator>Feed Writer</dc:creator>"),
            "RSS should carry the display name: {rss}"
        );

        let atom_path = atom_of(&path);
        let (status, atom) = fetch_feed(app, &query, &atom_path).await;
        assert_eq!(status, StatusCode::OK, "{atom}");
        assert!(
            atom.contains("Feed Writer"),
            "Atom should carry the display name: {atom}"
        );

        unregister(app, &query).await;
        let _ = item_id;
    });
}

/// A display name the account chose deliberately, even one containing `@`,
/// is not the email-shaped login name the feed filters out: it must still
/// reach both feed formats, as is.
#[test]
fn a_display_name_containing_an_at_sign_still_reaches_both_feed_formats() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let (author_id, _) = user_holding(app, "b311feedat", &[]).await;
        set_display_name(app, author_id, "Writer @ Home").await;

        let stamp = Uuid::now_v7().simple().to_string();
        let path = format!("/rss/b311-feed-at-{stamp}.xml");
        let mut query = feed_query(&format!("b311_feed_at_{stamp}"), &path);
        query.definition.filters.push(
            serde_json::from_value(serde_json::json!({
                "field": "title",
                "operator": "contains",
                "value": &stamp[8..],
            }))
            .expect("title filter"),
        );

        let item_id = item_by(app, author_id, &format!("B311 feed item at {stamp}")).await;

        register(app, &query).await;
        let (status, rss) = fetch_feed(app, &query, &path).await;
        assert_eq!(status, StatusCode::OK, "{rss}");
        assert!(
            rss.contains("<dc:creator>Writer @ Home</dc:creator>"),
            "RSS should carry the display name even with an '@' in it: {rss}"
        );

        let atom_path = atom_of(&path);
        let (status, atom) = fetch_feed(app, &query, &atom_path).await;
        assert_eq!(status, StatusCode::OK, "{atom}");
        assert!(
            atom.contains("<author><name>Writer @ Home</name></author>"),
            "Atom should carry the display name even with an '@' in it: {atom}"
        );

        unregister(app, &query).await;
        let _ = item_id;
    });
}

#[test]
fn the_feed_author_shows_the_login_name_when_no_display_name_is_set() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let name = common::username("b311feedplain");
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let author_id = common::user_id_of(app, &name).await;

        let stamp = Uuid::now_v7().simple().to_string();
        let path = format!("/rss/b311-feed-plain-{stamp}.xml");
        let mut query = feed_query(&format!("b311_feed_plain_{stamp}"), &path);
        query.definition.filters.push(
            serde_json::from_value(serde_json::json!({
                "field": "title",
                "operator": "contains",
                "value": &stamp[8..],
            }))
            .expect("title filter"),
        );

        let item_id = item_by(app, author_id, &format!("B311 feed item plain {stamp}")).await;

        register(app, &query).await;
        let (status, rss) = fetch_feed(app, &query, &path).await;
        assert_eq!(status, StatusCode::OK, "{rss}");
        assert!(
            rss.contains(&format!("<dc:creator>{name}</dc:creator>")),
            "with no display name set, the login name carries exactly as before: {rss}"
        );

        let atom_path = atom_of(&path);
        let (status, atom) = fetch_feed(app, &query, &atom_path).await;
        assert_eq!(status, StatusCode::OK, "{atom}");
        assert!(
            atom.contains(&format!("<author><name>{name}</name></author>")),
            "with no display name set, Atom's author carries the login name exactly as before: {atom}"
        );

        unregister(app, &query).await;
        let _ = item_id;
    });
}

// ─── "Logged in as" ───────────────────────────────────────────────────────────

#[test]
fn logged_in_as_shows_the_display_name_when_set() {
    run_test(async {
        let app = shared_app().await;
        let (user_id, cookies) = user_holding(app, "b311loggedin", &[]).await;
        set_display_name(app, user_id, "Nav Bar Name").await;

        let (status, html) = get(app, &cookies, "/user/profile").await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(
            html.contains("Logged in as Nav Bar Name"),
            "the nav should greet the viewer by their display name: {html}"
        );
    });
}

#[test]
fn logged_in_as_shows_the_login_name_when_no_display_name_is_set() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("b311loggedinplain");
        let cookies = app
            .create_and_login_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;

        let (status, html) = get(app, &cookies, "/user/profile").await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(
            html.contains(&format!("Logged in as {name}")),
            "with no display name set, the login name shows exactly as before: {html}"
        );
    });
}

// ─── Public profile page ──────────────────────────────────────────────────────

#[test]
fn the_public_profile_page_shows_the_display_name_when_set() {
    run_test(async {
        let app = shared_app().await;
        let (target_id, _) = user_holding(app, "b311profiletarget", &[]).await;
        set_display_name(app, target_id, "Profile Page Name").await;
        let (_, viewer_cookies) =
            user_holding(app, "b311profileviewer", &["access user profiles"]).await;

        let (status, html) = get(app, &viewer_cookies, &format!("/user/{target_id}")).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(
            html.contains("<title>Profile Page Name"),
            "the page title should carry the display name: {html}"
        );
        assert!(
            html.contains("user-profile__name\">Profile Page Name<"),
            "the heading should carry the display name, not the login name: {html}"
        );
    });
}

#[test]
fn the_public_profile_page_shows_the_login_name_when_no_display_name_is_set() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("b311profileplain");
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let target_id = common::user_id_of(app, &name).await;
        let (_, viewer_cookies) =
            user_holding(app, "b311profileviewer2", &["access user profiles"]).await;

        let (status, html) = get(app, &viewer_cookies, &format!("/user/{target_id}")).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(
            html.contains(&format!("user-profile__name\">{name}<")),
            "with no display name set, the heading shows the login name exactly as before: {html}"
        );
    });
}

// ─── The login name is still the identifier ──────────────────────────────────

#[test]
fn signing_in_still_uses_the_login_name_not_the_display_name() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("b311loginid");
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let user_id = common::user_id_of(app, &name).await;
        set_display_name(app, user_id, "Totally Different Name").await;

        // Logging in with the login name still works.
        let cookies = app.login(&name, "test-password-123").await;
        assert!(!cookies.is_empty());

        // The display name is not an alternate login: it is not even the
        // account's `name` as far as a lookup is concerned.
        let by_display_name = User::find_by_name(&app.db, "Totally Different Name")
            .await
            .expect("query");
        assert!(
            by_display_name.is_none(),
            "a display name must never resolve a login lookup"
        );
    });
}

// ─── Escaping ─────────────────────────────────────────────────────────────────

#[test]
fn the_display_name_is_escaped_once_in_html() {
    run_test(async {
        let app = shared_app().await;
        let (author_id, _) = user_holding(app, "b311escape", &[]).await;
        set_display_name(app, author_id, "<script>alert(1)</script>").await;
        let id = item_by(app, author_id, "B311 escaping").await;

        let (status, html) = get(app, "", &format!("/item/{id}")).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(
            html.contains("&lt;script&gt;alert(1)&lt;&#x2F;script&gt;")
                || html.contains("&lt;script&gt;alert(1)&lt;/script&gt;"),
            "escaped once, so the browser shows text, not a tag: {html}"
        );
        assert!(
            !html.contains("<script>alert(1)</script>"),
            "never unescaped: {html}"
        );
        assert!(!html.contains("&amp;lt;"), "never escaped twice: {html}");
    });
}

// ─── Import ───────────────────────────────────────────────────────────────────

fn delete_user_named_on_exit(app: &TestApp, name: &str) {
    let db = app.db.clone();
    let name = name.to_string();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE name = $1")
            .bind(&name)
            .execute(&db)
            .await;
    });
}

#[test]
fn an_imported_user_record_can_set_a_display_name() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("b311imported");
        delete_user_named_on_exit(app, &name);
        let id = Uuid::now_v7();
        let line = serde_json::json!({
            "type": "user",
            "id": id,
            "name": name,
            "display_name": "Imported Display Name",
            "status": 1,
            "created": 1_700_000_000,
        });
        let text = format!("{line}\n");

        let report = import(&app.state, text.as_bytes(), false)
            .await
            .expect("the import succeeds");
        assert_eq!(report.of("user").created, 1, "{report:?}");

        let user = User::find_by_id(&app.db, id)
            .await
            .unwrap()
            .expect("the account exists");
        assert_eq!(user.name, name, "the login name is untouched");
        assert_eq!(user.display_name, "Imported Display Name");
        assert_eq!(user.shown_name(), "Imported Display Name");
    });
}

#[test]
fn an_imported_user_record_with_no_display_name_shows_the_login_name() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("b311importedplain");
        delete_user_named_on_exit(app, &name);
        let id = Uuid::now_v7();
        let line = serde_json::json!({
            "type": "user",
            "id": id,
            "name": name,
            "status": 1,
            "created": 1_700_000_000,
        });
        let text = format!("{line}\n");

        let report = import(&app.state, text.as_bytes(), false)
            .await
            .expect("the import succeeds");
        assert_eq!(report.of("user").created, 1, "{report:?}");

        let user = User::find_by_id(&app.db, id)
            .await
            .unwrap()
            .expect("the account exists");
        assert_eq!(user.display_name, "");
        assert_eq!(user.shown_name(), name, "falls back to the login name");
    });
}

/// A display name with multibyte characters is measured in characters, the
/// same unit `VARCHAR(255)` itself counts in, not UTF-8 bytes: 128 copies of
/// an accented letter is 128 characters but 256 bytes, and must still be
/// accepted and stored exactly.
#[test]
fn an_imported_user_record_keeps_a_long_multibyte_display_name_intact() {
    run_test(async {
        let app = shared_app().await;
        let name = common::username("b311importedwide");
        delete_user_named_on_exit(app, &name);
        let id = Uuid::now_v7();
        let display_name: String = std::iter::repeat_n('\u{e9}', 128).collect();
        let line = serde_json::json!({
            "type": "user",
            "id": id,
            "name": name,
            "display_name": &display_name,
            "status": 1,
            "created": 1_700_000_000,
        });
        let text = format!("{line}\n");

        let report = import(&app.state, text.as_bytes(), false)
            .await
            .expect("the import succeeds");
        assert_eq!(report.of("user").created, 1, "{report:?}");

        let user = User::find_by_id(&app.db, id)
            .await
            .unwrap()
            .expect("the account exists");
        assert_eq!(user.display_name, display_name);
    });
}

// ─── CLI ──────────────────────────────────────────────────────────────────────

mod cli {
    use std::path::{Path, PathBuf};
    use std::process::Stdio;

    use tokio::io::AsyncWriteExt;
    use tokio::process::Command;
    use trovato_test_utils::ScratchDb;

    const PASSWORD: &str = "b311-cli-password-1";

    fn bin() -> PathBuf {
        PathBuf::from(env!("CARGO_BIN_EXE_trovato"))
    }

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let dir = std::env::temp_dir()
                .join(format!("trovato-{label}-{}", uuid::Uuid::now_v7().simple()));
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn command(database_url: &str, work: &TempDir) -> Command {
        let mut cmd = Command::new(bin());
        cmd.env_clear()
            .current_dir(&work.0)
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("DATABASE_URL", database_url)
            .env("REDIS_URL", trovato_test_utils::env::redis_url())
            .env("DATABASE_MAX_CONNECTIONS", "5")
            .env("RUST_LOG", "warn")
            .env("TEMPLATES_DIR", repo_root().join("templates"))
            .env("STATIC_DIR", repo_root().join("static"))
            .env("UPLOADS_DIR", work.0.join("uploads"))
            .env("THEMES_DIR", work.0.join("themes"))
            .env("PLUGINS_DIR", work.0.join("plugins"))
            .env("COOKIE_SECURE", "never")
            .kill_on_drop(true);
        cmd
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

    async fn run(database_url: &str, args: &[&str], stdin: &str) -> Ran {
        let work = TempDir::new("b311-cli");
        let mut child = command(database_url, &work)
            .args(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn trovato");
        let mut input = child.stdin.take().unwrap();
        input.write_all(stdin.as_bytes()).await.unwrap();
        drop(input);
        let out = child.wait_with_output().await.unwrap();
        Ran {
            code: out.status.code(),
            stdout: String::from_utf8_lossy(&out.stdout).to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).to_string(),
        }
    }

    async fn migrated(label: &str) -> ScratchDb {
        let db = ScratchDb::create(label).await;
        trovato_kernel::db::run_migrations(db.pool())
            .await
            .expect("migrate the scratch database");
        db
    }

    #[tokio::test]
    async fn user_create_can_set_a_display_name() {
        let db = migrated("b311_cli_display_name").await;
        let ran = run(
            &db.url(),
            &[
                "user",
                "create",
                "b311_cli_dana",
                "--mail",
                "dana@example.com",
                "--display-name",
                "Dana From The CLI",
            ],
            &format!("{PASSWORD}\n"),
        )
        .await;
        assert_eq!(ran.code, Some(0), "{}", ran.all());

        let display_name: String =
            sqlx::query_scalar("SELECT display_name FROM users WHERE name = $1")
                .bind("b311_cli_dana")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(display_name, "Dana From The CLI");
    }
}
