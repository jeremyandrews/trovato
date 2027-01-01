#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Search takes the plugins' `tap_item_access` answers in (B401).
//!
//! The item check asks the plugins about a row the published fast path does
//! not open: a Grant opens it, a Deny shuts it. Search decides in SQL, which
//! cannot ask a plugin, so before B401 it left out a row only a plugin opens
//! (the blog plugin's author on their own unpublished post) and counted a row
//! a plugin shuts in its total, while the per page check dropped it from the
//! page. Search now asks the plugins about the matching rows they may decide
//! and takes their answers into both statements. The media library takes
//! them in the same way (B437).
//!
//! Loads `trovato_blog` (the explicit unpublished grant to a post's author)
//! and the fixture `test_item_deny` (a Deny on viewing `test_view_denied`
//! items). Requires Postgres, Redis and both plugins' `.wasm` (built by CI
//! before the test job).

mod common;

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use common::{TestApp, run_test};
use trovato_kernel::models::Item;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const DENY_PLUGIN: &str = "test_item_deny";
const BLOG_PLUGIN: &str = "trovato_blog";
const VIEW_DENIED_TYPE: &str = "test_view_denied";

/// Held while the fixture plugin is enabled for an app to load it, by every
/// test binary that loads it, so one never disables it under another.
const DENY_FIXTURE_LOCK: i64 = 0x_B690_0000_0002;

/// Serializes seeding of the item types across binaries and shards.
const TYPE_SEED_LOCK: i64 = 0x_B401_0000_0002;

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app()))
            .join()
            .expect("search plugin access app init thread panicked")
    })
}

/// Enable the fixture and the blog plugin, build an app that loads them, and
/// disable the fixture again so no app built later loads it. The blog
/// plugin is on by default, so it is left on.
async fn build_app() -> TestApp {
    trovato_test_utils::env::load_dotenv();
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&database_url).await;
    let pool = sqlx::PgPool::connect(&database_url)
        .await
        .expect("connect for fixture setup");

    let mut lock = pool.begin().await.expect("begin fixture lock");
    common::wait_for_key_in(&mut lock, DENY_FIXTURE_LOCK).await;
    trovato_kernel::plugin::status::install_plugin(&pool, DENY_PLUGIN, "1.0.0")
        .await
        .unwrap_or_else(|e| panic!("failed to install '{DENY_PLUGIN}': {e:#}"));
    sqlx::query("UPDATE plugin_status SET status = 1 WHERE name = $1")
        .bind(BLOG_PLUGIN)
        .execute(&pool)
        .await
        .expect("enable the blog plugin");

    let app = TestApp::with_config(|config| {
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
    })
    .await;

    sqlx::query("UPDATE plugin_status SET status = 0 WHERE name = $1")
        .bind(DENY_PLUGIN)
        .execute(&pool)
        .await
        .expect("disable the fixture plugin");
    lock.commit().await.expect("release the fixture lock");
    pool.close().await;

    seed_types(&app).await;
    app
}

/// The item types the items below are of. Permanent fixtures: found, not
/// made again, on a second run (`blog` is also seeded by other tests).
async fn seed_types(app: &TestApp) {
    let mut tx = app.db.begin().await.expect("begin type seed");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TYPE_SEED_LOCK)
        .execute(&mut *tx)
        .await
        .expect("take type seed lock");
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, \
         plugin, settings) \
         VALUES ('blog', 'Blog Post', 'A blog entry with body and tags', true, 'Title', \
         'trovato_blog', '{\"fields\": []}'::jsonb) \
         ON CONFLICT (type) DO NOTHING",
    )
    .execute(&mut *tx)
    .await
    .expect("seed the blog type");
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, \
         plugin, settings) \
         VALUES ($1, 'View denied', 'Items a fixture plugin denies view on', true, 'Title', \
         'core', '{\"fields\": []}'::jsonb) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(VIEW_DENIED_TYPE)
    .execute(&mut *tx)
    .await
    .expect("seed the view denied type");
    tx.commit().await.expect("commit type seed");
}

/// What one test made, deleted when it ends.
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
    });
    made
}

async fn user(app: &TestApp, made: &Arc<Mutex<Made>>) -> Uuid {
    let id = Uuid::now_v7();
    let name = format!("b401p{}", id.simple());
    sqlx::query("INSERT INTO users (id, name, pass, mail) VALUES ($1, $2, '', $3)")
        .bind(id)
        .bind(&name)
        .bind(format!("{name}@example.invalid"))
        .execute(&app.db)
        .await
        .expect("insert user");
    made.lock().unwrap().users.push(id);
    id
}

async fn item(
    app: &TestApp,
    made: &Arc<Mutex<Made>>,
    item_type: &str,
    title: &str,
    author: Uuid,
    published: bool,
) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, fields, status, author_id, stage_id, \
                           created, changed, language) \
         VALUES ($1, $2, $3, '{}'::jsonb, $4, $5, $6, $7, $7, 'en')",
    )
    .bind(id)
    .bind(item_type)
    .bind(title)
    .bind(i16::from(published))
    .bind(author)
    .bind(LIVE_STAGE_ID)
    .bind(chrono::Utc::now().timestamp())
    .execute(&app.db)
    .await
    .expect("insert item");
    made.lock().unwrap().items.push(id);
    id
}

/// A word only this test's items carry.
fn marker() -> String {
    format!("bfourplug{}", Uuid::now_v7().simple())
}

/// What `viewer` finds searching `query` on Live: the page's ids, its total,
/// and the ids the per page check keeps.
async fn search(viewer: &UserContext, query: &str) -> (BTreeSet<Uuid>, i64, BTreeSet<Uuid>) {
    let state = &app().state;
    let visibility = state
        .items()
        .search_visibility(viewer, &[LIVE_STAGE_ID])
        .await;
    let found = state
        .search()
        .search_unrecorded(query, &visibility, 100, 0)
        .await
        .expect("search");
    let ids = found.results.iter().map(|r| r.id).collect();
    let total = found.total;
    let kept = state
        .items()
        .filter_search_results(found.results, viewer)
        .await
        .into_iter()
        .map(|r| r.id)
        .collect();
    (ids, total, kept)
}

async fn may_view(id: Uuid, viewer: &UserContext) -> bool {
    let item = Item::find_by_id(&app().db, id)
        .await
        .expect("load")
        .expect("item exists");
    app()
        .state
        .items()
        .check_access(&item, "view", viewer)
        .await
        .expect("check")
}

/// A blog author finds their own unpublished post, which the blog plugin
/// opens to them and no role grant does, and it is counted; another viewer
/// neither finds nor counts it.
#[test]
fn a_plugin_grant_lets_search_find_and_count_the_item() {
    run_test(async {
        let app = app();
        let made = track(app);
        let word = marker();
        let author = user(app, &made).await;
        let other = user(app, &made).await;
        let draft = item(app, &made, "blog", &format!("{word} draft"), author, false).await;
        let public = item(app, &made, "blog", &format!("{word} public"), other, true).await;

        let as_author = UserContext::authenticated(author, vec!["access content".to_string()]);
        let as_other = UserContext::authenticated(other, vec!["access content".to_string()]);
        assert!(
            may_view(draft, &as_author).await,
            "the blog plugin opens the draft to its author"
        );
        assert!(!may_view(draft, &as_other).await);

        let (ids, total, kept) = search(&as_author, &word).await;
        assert_eq!(ids, BTreeSet::from([draft, public]), "the author's search");
        assert_eq!(total, 2, "the author's total counts the draft");
        assert_eq!(kept, ids, "the page check drops nothing");

        let (ids, total, _) = search(&as_other, &word).await;
        assert_eq!(ids, BTreeSet::from([public]), "another viewer's search");
        assert_eq!(total, 1);
    });
}

/// An item a plugin refuses the viewer is neither shown nor counted, though
/// the viewer's `view any content` admits it; a published one on Live is
/// still found, since the published fast path decides before any plugin.
#[test]
fn a_plugin_deny_takes_the_item_out_of_the_page_and_the_total() {
    run_test(async {
        let app = app();
        let made = track(app);
        let word = marker();
        let author = user(app, &made).await;
        let viewer = user(app, &made).await;
        let denied = item(
            app,
            &made,
            VIEW_DENIED_TYPE,
            &format!("{word} denied draft"),
            author,
            false,
        )
        .await;
        let fast_path = item(
            app,
            &made,
            VIEW_DENIED_TYPE,
            &format!("{word} denied published"),
            author,
            true,
        )
        .await;
        let granted = item(app, &made, "blog", &format!("{word} draft"), author, false).await;

        let ctx = UserContext::authenticated(
            viewer,
            vec!["access content".to_string(), "view any content".to_string()],
        );
        assert!(
            !may_view(denied, &ctx).await,
            "the fixture's Deny shuts the draft"
        );
        assert!(may_view(fast_path, &ctx).await);
        assert!(may_view(granted, &ctx).await);

        let (ids, total, kept) = search(&ctx, &word).await;
        assert_eq!(ids, BTreeSet::from([fast_path, granted]));
        assert_eq!(total, 2, "the denied draft is not counted");
        assert_eq!(kept, ids, "the page check drops nothing");

        // Nor is it found by what is said on it.
        let said = marker();
        for host in [denied, fast_path, granted] {
            let seed = common::comments::Seed::new(host, Uuid::nil(), &said);
            seed.store(&app.db).await;
        }
        let (ids, total, kept) = search(&ctx, &said).await;
        assert_eq!(ids, BTreeSet::from([fast_path, granted]));
        assert_eq!(total, 2, "the denied draft is not counted");
        assert_eq!(kept, ids, "the page check drops nothing");
    });
}

#[test]
fn blog_draft_routes_refuse_anonymous_and_allow_the_author_to_view() {
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};

    run_test(async {
        let app = app();
        let made = track(app);
        let (author, cookies) = common::user_holding(app, "b466", &["access content"]).await;
        made.lock().unwrap().users.push(author);
        let own = item(app, &made, "blog", "Author draft", author, false).await;
        let unowned = item(app, &made, "blog", "Authorless draft", Uuid::nil(), false).await;

        for (path, session, expected) in [
            (format!("/item/{own}"), cookies.as_str(), StatusCode::OK),
            (format!("/item/{unowned}"), "", StatusCode::NOT_FOUND),
            (format!("/item/{unowned}/edit"), "", StatusCode::NOT_FOUND),
            (format!("/item/{unowned}/delete"), "", StatusCode::FORBIDDEN),
        ] {
            let request = Request::get(&path)
                .header(header::ACCEPT, "text/html")
                .body(Body::empty())
                .unwrap();
            let response = app.request_with_cookies(request, session).await;
            assert_eq!(response.status(), expected, "{path}");
        }
    });
}

/// The media library takes the plugins' answers in too (B437): a file on an
/// item a plugin shuts is not listed or counted, even to a viewer whose role
/// grant opens the item, and a file on an item only a plugin opens is. The
/// download answer agrees.
#[test]
fn the_media_listing_takes_the_plugins_answers_in() {
    run_test(async {
        let app = app();
        let made = track(app);
        let word = marker();
        let uploader = user(app, &made).await;
        let author = user(app, &made).await;
        let other = user(app, &made).await;

        let files: Arc<Mutex<Vec<Uuid>>> = Arc::default();
        let to_remove = files.clone();
        let file_service = app.state.files().clone();
        common::defer_cleanup(move || async move {
            let ids = to_remove.lock().unwrap().clone();
            for id in ids {
                let _ = file_service.delete(id).await;
            }
        });
        let attach = |label: &'static str, item: Uuid| {
            let word = word.clone();
            let files = files.clone();
            async move {
                let up = app
                    .state
                    .files()
                    .upload(
                        uploader,
                        &format!("{word}-{label}.txt"),
                        "text/plain",
                        b"b437",
                    )
                    .await
                    .expect("upload");
                files.lock().unwrap().push(up.id);
                app.state
                    .files()
                    .mark_permanent(up.id)
                    .await
                    .expect("permanent");
                // The item's text shows the file, as a save records it.
                let path = up.uri.trim_start_matches("local://");
                let (item_type, fields): (String, serde_json::Value) = sqlx::query_as(
                    "UPDATE item SET fields = COALESCE(fields, '{}') || jsonb_build_object('attached', $2::text) \
                     WHERE id = $1 RETURNING type, fields",
                )
                .bind(item)
                .bind(format!("<a href=\"/files/{path}\">file</a>"))
                .fetch_one(&app.db)
                .await
                .expect("attach");
                let mut conn = app.db.acquire().await.unwrap();
                trovato_kernel::content::media::adopt_files(
                    &mut conn,
                    trovato_kernel::content::item_write::ItemRow {
                        id: item,
                        item_type: &item_type,
                        fields: &fields,
                        menu: None,
                    },
                    &[up.id],
                    &trovato_kernel::file::address::Named::default(),
                    None,
                    None,
                )
                .await
                .expect("give the file its media item");
                up.uri
            }
        };
        // The author's unpublished items: one the fixture plugin denies, one
        // the blog plugin grants them.
        let denied = item(
            app,
            &made,
            VIEW_DENIED_TYPE,
            &format!("{word} denied"),
            author,
            false,
        )
        .await;
        let post = item(app, &made, "blog", &format!("{word} post"), author, false).await;
        let denied_uri = attach("denied", denied).await;
        let post_uri = attach("post", post).await;

        let listed = |viewer: UserContext| {
            let word = word.clone();
            async move {
                let scope = trovato_kernel::file::MediaScope::VisibleTo(
                    app.state
                        .items()
                        .media_viewer(&viewer, &[LIVE_STAGE_ID])
                        .await,
                );
                let status = Some(trovato_kernel::file::FileStatus::Permanent);
                let rows = app
                    .state
                    .files()
                    .list_filtered_media(status, None, Some(&word), &scope, "name", 100, 0)
                    .await
                    .expect("list");
                let total = app
                    .state
                    .files()
                    .count_filtered_media(status, None, Some(&word), &scope)
                    .await
                    .expect("count");
                let names: BTreeSet<String> = rows.into_iter().map(|f| f.filename).collect();
                (names, total)
            }
        };
        let serves = |uri: String, viewer: UserContext| async move {
            app.state
                .items()
                .can_serve_file(&uri, &viewer)
                .await
                .expect("file access")
        };
        let post_name = format!("{word}-post.txt");

        // The author's role grant opens both drafts; the plugins shut one.
        let as_author = UserContext::authenticated(
            author,
            vec![
                "access content".to_string(),
                "view own unpublished content".to_string(),
            ],
        );
        assert!(!may_view(denied, &as_author).await, "the fixture denies");
        assert_eq!(
            listed(as_author.clone()).await,
            (BTreeSet::from([post_name.clone()]), 1),
            "the author lists the post's file, not the denied one"
        );
        assert!(!serves(denied_uri.clone(), as_author.clone()).await);
        assert!(serves(post_uri.clone(), as_author).await);

        // Without a role grant, only the blog plugin opens the post.
        let plain_author = UserContext::authenticated(author, vec!["access content".to_string()]);
        assert!(
            may_view(post, &plain_author).await,
            "the blog plugin grants"
        );
        assert_eq!(
            listed(plain_author.clone()).await,
            (BTreeSet::from([post_name]), 1),
            "a plugin grant lists the post's file"
        );
        assert!(serves(post_uri.clone(), plain_author).await);

        // Anyone else: neither.
        let as_other = UserContext::authenticated(other, vec!["access content".to_string()]);
        assert_eq!(listed(as_other.clone()).await, (BTreeSet::new(), 0));
        assert!(!serves(denied_uri, as_other.clone()).await);
        assert!(!serves(post_uri, as_other).await);
    });
}
