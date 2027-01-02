#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The shared page cache (B313): anonymous HTML pages the kernel already
//! judges safe to share (B303) are rendered once, stored in Redis, and served
//! to every server until a recorded write or the time to live ends them.
//!
//! Every page here is read under the `it` URL prefix, the one language source
//! always safe to share (see `edge_cache_test.rs`), except where a scenario is
//! about the unprefixed address. Requests carry a `Host` header: a request
//! without one is never cached.
//!
//! Requires Postgres + Redis. Each test builds its own `TestApp` (it sets its
//! own `PAGE_CACHE_TTL`); `TEST_SERIAL` keeps the process-wide purge set
//! one test's at a time.

mod common;

use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use common::{TestApp, run_test};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, SiteConfig, UpdateItem};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const ITEM_TYPE: &str = "page_cache_test_item";
const TYPE_SEED_LOCK: i64 = 0x_B313_0000_0001;
const HOST: &str = "page-cache.test";
const HIT_HEADER: &str = "x-trovato-page-cache";

static TEST_SERIAL: common::SiteLock = common::SiteLock::new("page_cache_purge");

/// Maintenance mode answers every page 503, in both processes: the one test
/// that turns it on holds this alone, the rest hold it shared.
static MAINTENANCE: common::SiteLock = common::SiteLock::new("maintenance_mode");

/// `TestApp::with_config`, and the app's pool closed when the test ends. The app
/// keeps background tasks that hold the pool, so a dropped app's connections
/// stay open for the life of the process: one per test here would run the
/// server out of connections beside the other copy of this binary.
async fn build_app(customize: impl FnOnce(&mut trovato_kernel::config::Config)) -> TestApp {
    let app = TestApp::with_config(customize).await;
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        pool.close().await;
    });
    app
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

async fn app_with_page_cache(ttl: u64) -> TestApp {
    build_app(|c| {
        c.database_max_connections = 4;
        c.runtime.page_cache.ttl_secs = ttl;
        c.runtime.edge_cache.max_age = 60;
        c.runtime.edge_cache.s_maxage = 600;
    })
    .await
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
         VALUES ($1, 'Page Cache Test', 'Fixture type for page cache tests', true, 'Title', 'core', $2) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(ITEM_TYPE)
    .bind(&settings)
    .execute(&mut *tx)
    .await
    .expect("seed page cache test item type");
    tx.commit().await.expect("commit type seed");
    // This target owns the type: remove it, and whatever still uses it, at the end.
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(ITEM_TYPE)
            .execute(&pool)
            .await;
        let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(ITEM_TYPE)
            .execute(&pool)
            .await;
    });
    app.state
        .content_types()
        .replace(ITEM_TYPE, "Page Cache Test", Some("Fixture"), settings)
        .await
        .ok();
}

async fn create_item(app: &TestApp, title: &str) -> Uuid {
    ensure_item_type(app).await;
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: ITEM_TYPE.to_string(),
                title: title.to_string(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("page cache test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create item")
        .id;
    let pool = app.db.clone();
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
    id
}

async fn retitle(app: &TestApp, id: Uuid, title: &str) {
    app.state
        .items()
        .update(
            id,
            UpdateItem {
                title: Some(title.to_string()),
                log: Some("page cache test".to_string()),
                status: None,
                promote: None,
                sticky: None,
                fields: None,
                stage_id: None,
                author_id: None,
                created: None,
            },
            &admin(),
        )
        .await
        .expect("update item");
}

fn item_path(id: Uuid) -> String {
    format!("/it/item/{id}")
}

fn request(path: &str) -> axum::http::request::Builder {
    Request::get(path).header(header::HOST, HOST)
}

async fn get(app: &TestApp, path: &str) -> Response {
    app.request(request(path).body(Body::empty()).unwrap())
        .await
}

async fn get_on(app: &TestApp, path: &str, host: &str, proto: Option<&str>) -> Response {
    let mut builder = Request::get(path).header(header::HOST, host);
    if let Some(proto) = proto {
        builder = builder.header("x-forwarded-proto", proto);
    }
    app.request(builder.body(Body::empty()).unwrap()).await
}

async fn head(app: &TestApp, path: &str) -> Response {
    app.request(
        Request::head(path)
            .header(header::HOST, HOST)
            .body(Body::empty())
            .unwrap(),
    )
    .await
}

fn header_str(response: &Response, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

fn marker(response: &Response) -> Option<String> {
    header_str(response, HIT_HEADER)
}

async fn body_string(response: Response) -> String {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

/// Run the drain the way the background task does, so a recorded write
/// reaches the page cache.
async fn drain(app: &TestApp) {
    trovato_kernel::edge_cache::drain_now(&app.state).await;
}

/// A fresh URL (so no earlier test's entry can answer): the same item page
/// with a query string nothing reads.
fn unique(path: &str) -> String {
    format!("{path}?pc={}", Uuid::now_v7().simple())
}

// --- (a) miss then hit, no database for the hit ---

#[test]
fn a_second_anonymous_get_is_served_from_the_page_cache() {
    run_test(async {
        TEST_SERIAL.hold().await;
        MAINTENANCE.hold_shared().await;
        let app = app_with_page_cache(300).await;
        let id = create_item(&app, "B313 stored title").await;
        let path = unique(&item_path(id));

        let first = get(&app, &path).await;
        assert_eq!(first.status(), StatusCode::OK);
        assert_eq!(marker(&first).as_deref(), Some("miss"));
        let first_body = body_string(first).await;
        assert!(first_body.contains("B313 stored title"));

        // Change the row behind the cache's back: a hit does not read it.
        sqlx::query("UPDATE item SET title = 'B313 changed behind the cache' WHERE id = $1")
            .bind(id)
            .execute(&app.db)
            .await
            .unwrap();

        let second = get(&app, &path).await;
        assert_eq!(marker(&second).as_deref(), Some("hit"));
        let second_body = body_string(second).await;
        assert_eq!(first_body, second_body);
        assert!(!second_body.contains("changed behind the cache"));
    });
}

// --- (b) HEAD after a stored GET ---

#[test]
fn a_head_after_a_stored_get_is_a_hit_with_no_body() {
    run_test(async {
        TEST_SERIAL.hold().await;
        MAINTENANCE.hold_shared().await;
        let app = app_with_page_cache(300).await;
        let id = create_item(&app, "B313 head").await;
        let path = unique(&item_path(id));

        let first = get(&app, &path).await;
        assert_eq!(marker(&first).as_deref(), Some("miss"));
        let content_type = header_str(&first, "content-type");
        let _ = body_string(first).await;

        let response = head(&app, &path).await;
        assert_eq!(marker(&response).as_deref(), Some("hit"));
        assert_eq!(header_str(&response, "content-type"), content_type);
        assert!(body_string(response).await.is_empty());
    });
}

// --- (c) a hit carries what B303 sends on a miss ---

#[test]
fn a_hit_carries_the_cache_control_and_tags_a_miss_carries() {
    run_test(async {
        TEST_SERIAL.hold().await;
        MAINTENANCE.hold_shared().await;
        let app = app_with_page_cache(300).await;
        let id = create_item(&app, "B313 headers").await;
        let path = unique(&item_path(id));

        let miss = get(&app, &path).await;
        assert_eq!(marker(&miss).as_deref(), Some("miss"));
        let hit = get(&app, &path).await;
        assert_eq!(marker(&hit).as_deref(), Some("hit"));
        for name in ["cache-control", "surrogate-key", "vary"] {
            assert!(header_str(&miss, name).is_some(), "{name} on the miss");
            assert_eq!(header_str(&miss, name), header_str(&hit, name), "{name}");
        }
        assert_eq!(
            header_str(&hit, "cache-control").as_deref(),
            Some("public, max-age=60, s-maxage=600")
        );
        assert!(
            header_str(&hit, "surrogate-key")
                .unwrap()
                .contains(&format!("item:{id}"))
        );
    });
}

// --- (d) invalidation by write ---

#[test]
fn a_recorded_write_evicts_exactly_the_pages_it_changed() {
    run_test(async {
        TEST_SERIAL.hold().await;
        MAINTENANCE.hold_shared().await;
        let app = app_with_page_cache(300).await;
        let id = create_item(&app, "B313 before").await;
        let other = create_item(&app, "B313 other").await;
        let path = unique(&item_path(id));
        // The first render of an item type may record writes of its own (the
        // type's default display); settle them before measuring.
        let _ = get(&app, &unique(&item_path(id))).await;
        drain(&app).await;

        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("miss"));
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("hit"));

        // A purge that names only another item does not evict it. (A real item
        // save also records `site` today, because a menu label mirrors its
        // target's title, and that evicts every stored page; see "What a write
        // purges" in docs/deployment/cdn.md.)
        trovato_kernel::edge_cache::purge([
            trovato_kernel::edge_cache::tags::item_tag(other),
            trovato_kernel::edge_cache::tags::ITEMS.to_string(),
        ]);
        drain(&app).await;
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("hit"));

        // This item's write does, and the new title is what is rendered.
        retitle(&app, id, "B313 after").await;
        drain(&app).await;
        let after = get(&app, &path).await;
        assert_eq!(marker(&after).as_deref(), Some("miss"));
        assert!(body_string(after).await.contains("B313 after"));
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("hit"));

        // A site setting change evicts it (`site`).
        let key = format!("page_cache_test_{}", Uuid::now_v7().simple());
        SiteConfig::set(&app.db, &key, serde_json::json!("x"))
            .await
            .unwrap();
        let pool = app.db.clone();
        let cleanup_key = key.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM site_config WHERE key = $1")
                .bind(cleanup_key)
                .execute(&pool)
                .await;
        });
        drain(&app).await;
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("miss"));
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("hit"));

        // A tile change evicts it too.
        let tile = app
            .state
            .tiles()
            .create(trovato_kernel::models::tile::CreateTile {
                machine_name: format!("page_cache_{}", Uuid::now_v7().simple()),
                label: "B313 tile".to_string(),
                region: Some("sidebar".to_string()),
                tile_type: Some("custom_html".to_string()),
                config: Some(serde_json::json!({ "content": "<p>b313</p>" })),
                visibility: None,
                weight: Some(0),
                status: Some(1),
                plugin: Some("core".to_string()),
                stage_id: Some(LIVE_STAGE_ID),
            })
            .await
            .expect("create tile");
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query(common::tiles::REMOVE)
                .bind(tile.id)
                .execute(&pool)
                .await;
        });
        drain(&app).await;
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("miss"));
    });
}

// --- (e) a listing is evicted by any item save ---

#[test]
fn the_front_page_listing_is_evicted_when_any_item_is_saved() {
    run_test(async {
        TEST_SERIAL.hold().await;
        MAINTENANCE.hold_shared().await;
        let app = app_with_page_cache(300).await;
        let id = create_item(&app, "B313 listed").await;
        // The stock front page lists promoted items and carries `items`; the
        // default language is not URL prefixed, so read the prefixed address.
        let path = unique("/it/");
        drain(&app).await;

        let first = get(&app, &path).await;
        assert_eq!(first.status(), StatusCode::OK, "the prefixed front page");
        assert_eq!(marker(&first).as_deref(), Some("miss"));
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("hit"));
        retitle(&app, id, "B313 listed, edited").await;
        drain(&app).await;
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("miss"));

        // The listing's own dependency, `items` alone, evicts it.
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("hit"));
        trovato_kernel::edge_cache::purge([trovato_kernel::edge_cache::tags::ITEMS.to_string()]);
        drain(&app).await;
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("miss"));
    });
}

// --- (f) what is never stored ---

#[test]
fn nothing_is_stored_for_what_must_not_be_shared() {
    run_test(async {
        TEST_SERIAL.hold().await;
        MAINTENANCE.hold_shared().await;
        let app = app_with_page_cache(300).await;
        let id = create_item(&app, "B313 never").await;
        let path = unique(&item_path(id));

        // A session cookie, even a bogus one.
        let cookie = format!("{}=abc", trovato_kernel::session::SESSION_COOKIE_NAME);
        for _ in 0..2 {
            let response = app
                .request_with_cookies(request(&path).body(Body::empty()).unwrap(), &cookie)
                .await;
            assert_eq!(marker(&response), None, "a session cookie");
        }
        // Authorization.
        for _ in 0..2 {
            let response = app
                .request(
                    request(&path)
                        .header(header::AUTHORIZATION, "Bearer nothing")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await;
            assert_eq!(marker(&response), None, "Authorization");
        }
        // A page that sets a cookie.
        for _ in 0..2 {
            let response = get(&app, "/user/login").await;
            assert_eq!(marker(&response), None, "/user/login");
        }
        // A POST.
        let response = app
            .request(
                Request::post(&path)
                    .header(header::HOST, HOST)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(marker(&response), None, "a POST");
        // A 404.
        let missing = unique(&format!("/it/item/{}", Uuid::now_v7()));
        for _ in 0..2 {
            let response = get(&app, &missing).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
            assert_eq!(marker(&response), None, "a 404");
        }
        // A handler that set its own Cache-Control (/health).
        for _ in 0..2 {
            let response = get(&app, "/health").await;
            assert_eq!(marker(&response), None, "/health");
        }
        // An unprefixed page on a site with several languages.
        let unprefixed = unique(&format!("/item/{id}"));
        for _ in 0..2 {
            let response = get(&app, &unprefixed).await;
            assert_eq!(marker(&response), None, "an unprefixed page");
        }
        // The same URL with no cookie is still a plain miss then hit.
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("miss"));
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("hit"));
    });
}

#[test]
fn a_response_over_the_size_cap_is_not_stored() {
    run_test(async {
        TEST_SERIAL.hold().await;
        MAINTENANCE.hold_shared().await;
        let app = app_with_page_cache(300).await;
        let id = create_item(&app, "B313 big").await;
        let big = "x".repeat(trovato_kernel::cache::page::MAX_BODY_BYTES + 1024);
        sqlx::query("UPDATE item SET fields = jsonb_build_object('pad', $2::text) WHERE id = $1")
            .bind(id)
            .bind(&big)
            .execute(&app.db)
            .await
            .unwrap();
        let path = unique(&item_path(id));
        for _ in 0..2 {
            let response = get(&app, &path).await;
            let status = response.status();
            let marked = marker(&response);
            let body = body_string(response).await;
            assert_eq!(status, StatusCode::OK);
            assert!(
                body.len() > trovato_kernel::cache::page::MAX_BODY_BYTES,
                "the fixture must be over the cap, got {}",
                body.len()
            );
            assert_eq!(marked, None, "an oversized body");
        }
    });
}

// --- (g) a cookie never gets the stored copy ---

#[test]
fn a_request_with_the_session_cookie_never_gets_the_stored_page() {
    run_test(async {
        TEST_SERIAL.hold().await;
        MAINTENANCE.hold_shared().await;
        let app = app_with_page_cache(300).await;
        let id = create_item(&app, "B313 viewer before").await;
        let path = unique(&item_path(id));
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("miss"));
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("hit"));

        // The write is not drained: the stored copy is still the old title.
        retitle(&app, id, "B313 viewer after").await;
        let cookie = format!("{}=abc", trovato_kernel::session::SESSION_COOKIE_NAME);
        let response = app
            .request_with_cookies(request(&path).body(Body::empty()).unwrap(), &cookie)
            .await;
        assert_eq!(marker(&response), None);
        assert_eq!(
            header_str(&response, "cache-control").as_deref(),
            Some("private, no-store")
        );
        assert!(body_string(response).await.contains("viewer after"));
    });
}

// --- (h) maintenance mode wins over a stored page ---

#[test]
fn maintenance_mode_answers_503_not_the_stored_page() {
    run_test(async {
        TEST_SERIAL.hold().await;
        MAINTENANCE.hold().await;
        let app = app_with_page_cache(300).await;
        let id = create_item(&app, "B313 maintenance").await;
        let path = unique(&item_path(id));
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("miss"));
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("hit"));

        let key = trovato_kernel::middleware::maintenance::MAINTENANCE_MODE_KEY;
        SiteConfig::set(&app.db, key, serde_json::json!(true))
            .await
            .unwrap();
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = SiteConfig::set(&pool, key, serde_json::json!(false)).await;
        });
        let response = get(&app, &path).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(marker(&response), None);
        SiteConfig::set(&app.db, key, serde_json::json!(false))
            .await
            .unwrap();
    });
}

// --- (i) host and scheme are part of the key ---

#[test]
fn host_and_scheme_are_separate_entries() {
    run_test(async {
        TEST_SERIAL.hold().await;
        MAINTENANCE.hold_shared().await;
        let app = app_with_page_cache(300).await;
        let id = create_item(&app, "B313 keyed").await;
        let path = unique(&item_path(id));

        for (host, proto) in [
            ("one.test", None),
            ("two.test", None),
            ("one.test", Some("https")),
        ] {
            let first = get_on(&app, &path, host, proto).await;
            assert_eq!(marker(&first).as_deref(), Some("miss"), "{host} {proto:?}");
            let second = get_on(&app, &path, host, proto).await;
            assert_eq!(marker(&second).as_deref(), Some("hit"), "{host} {proto:?}");
        }
        // Host case does not split an entry.
        let again = get_on(&app, &path, "ONE.test", None).await;
        assert_eq!(marker(&again).as_deref(), Some("hit"));
        // A request with no Host header is never cached.
        let response = app
            .request(Request::get(&path).body(Body::empty()).unwrap())
            .await;
        assert_eq!(marker(&response), None);
    });
}

// --- (j) a write during a render leaves no stale entry ---

#[test]
fn a_write_that_lands_while_a_render_is_in_flight_leaves_no_stale_entry() {
    run_test(async {
        TEST_SERIAL.hold().await;
        MAINTENANCE.hold_shared().await;
        let app = Arc::new(app_with_page_cache(300).await);
        let id = create_item(&app, "B313 race before").await;
        let path = unique(&item_path(id));
        drain(&app).await;

        let reached = Arc::new(tokio::sync::Notify::new());
        let proceed = Arc::new(tokio::sync::Notify::new());
        let bare_path = path.split('?').next().unwrap().to_string();
        trovato_kernel::middleware::page_cache::STORE_GATE_ACTIVE
            .store(true, std::sync::atomic::Ordering::Relaxed);
        *trovato_kernel::middleware::page_cache::STORE_GATE
            .lock()
            .unwrap() = Some(trovato_kernel::middleware::page_cache::StoreGate {
            path: bare_path,
            reached: reached.clone(),
            proceed: proceed.clone(),
        });

        let slow = {
            let app = app.clone();
            let path = path.clone();
            tokio::spawn(async move { get(&app, &path).await })
        };
        // The render has finished and holds the old title, not yet stored.
        reached.notified().await;
        retitle(&app, id, "B313 race after").await;
        drain(&app).await;
        proceed.notify_one();
        let first = slow.await.unwrap();
        assert!(body_string(first).await.contains("race before"));

        let next = get(&app, &path).await;
        assert_eq!(marker(&next).as_deref(), Some("miss"), "nothing was stored");
        assert!(body_string(next).await.contains("race after"));
    });
}

// --- (k) clearing every cache evicts every page ---

#[test]
fn clearing_every_cache_evicts_every_stored_page() {
    run_test(async {
        TEST_SERIAL.hold().await;
        MAINTENANCE.hold_shared().await;
        let app = app_with_page_cache(300).await;
        let id = create_item(&app, "B313 clear").await;
        let path = unique(&item_path(id));
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("miss"));
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("hit"));

        // What `trovato cache clear` and the admin "Clear all caches" both run.
        trovato_kernel::cache::clear_everywhere(
            app.state.redis(),
            &trovato_kernel::cache::generation::CacheKind::ALL,
        )
        .await
        .unwrap();
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("miss"));
    });
}

// --- (l) off by default ---

#[test]
fn with_the_setting_unset_nothing_is_stored() {
    run_test(async {
        TEST_SERIAL.hold().await;
        MAINTENANCE.hold_shared().await;
        let app = app_with_page_cache(0).await;
        let id = create_item(&app, "B313 off").await;
        let path = unique(&item_path(id));
        for _ in 0..2 {
            assert_eq!(marker(&get(&app, &path).await), None);
        }
    });
}

// --- the tags themselves, apart from `site` ---

#[test]
fn a_page_is_evicted_by_its_own_item_tag_alone_and_a_listing_by_items_alone() {
    run_test(async {
        TEST_SERIAL.hold().await;
        MAINTENANCE.hold_shared().await;
        let app = app_with_page_cache(300).await;
        let id = create_item(&app, "B313 tags").await;
        let path = unique(&item_path(id));
        let listing = unique("/it/");
        let _ = get(&app, &unique(&item_path(id))).await;
        drain(&app).await;

        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("miss"));
        assert_eq!(marker(&get(&app, &listing).await).as_deref(), Some("miss"));
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("hit"));
        assert_eq!(marker(&get(&app, &listing).await).as_deref(), Some("hit"));

        // `items` alone leaves the item page and evicts the listing.
        trovato_kernel::edge_cache::purge([trovato_kernel::edge_cache::tags::ITEMS]);
        drain(&app).await;
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("hit"));
        assert_eq!(marker(&get(&app, &listing).await).as_deref(), Some("miss"));

        // The item's own tag alone evicts its page and leaves the listing.
        assert_eq!(marker(&get(&app, &listing).await).as_deref(), Some("hit"));
        trovato_kernel::edge_cache::purge([trovato_kernel::edge_cache::tags::item_tag(id)]);
        drain(&app).await;
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("miss"));
        assert_eq!(marker(&get(&app, &listing).await).as_deref(), Some("hit"));
    });
}

// --- a client's claim to be on https is not believed ---

#[test]
fn an_untrusted_peers_forwarded_proto_does_not_split_the_key() {
    run_test(async {
        TEST_SERIAL.hold().await;
        MAINTENANCE.hold_shared().await;
        let app = build_app(|c| {
            c.database_max_connections = 4;
            c.runtime.page_cache.ttl_secs = 300;
            c.trusted_proxies = Default::default();
        })
        .await;
        let id = create_item(&app, "B313 spoof").await;
        let path = unique(&item_path(id));
        let plain = get_on(&app, &path, HOST, None).await;
        assert_eq!(marker(&plain).as_deref(), Some("miss"));
        // Claiming https from a peer nobody trusts is the same request.
        let claimed = get_on(&app, &path, HOST, Some("https")).await;
        assert_eq!(marker(&claimed).as_deref(), Some("hit"));
    });
}

// --- losing the version hash never revives a purged page ---

#[test]
fn losing_the_version_hash_makes_every_stored_page_miss() {
    run_test(async {
        TEST_SERIAL.hold().await;
        MAINTENANCE.hold_shared().await;
        let app = app_with_page_cache(300).await;
        let id = create_item(&app, "B313 hash lost").await;
        let path = unique(&item_path(id));
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("miss"));
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("hit"));

        // What an eviction of the hash looks like to the cache.
        let mut conn = redis::Client::open(app.state.redis().get_connection_info().clone())
            .unwrap()
            .get_multiplexed_async_connection()
            .await
            .unwrap();
        let _: () = redis::cmd("DEL")
            .arg(trovato_kernel::cache::page::TAGS_KEY)
            .query_async(&mut conn)
            .await
            .unwrap();
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("miss"));
        assert_eq!(marker(&get(&app, &path).await).as_deref(), Some("hit"));
    });
}

/// Two servers of one kernel version on one Redis, one of them upgraded to
/// another stylesheet: each serves its own pages, so the upgraded one never
/// sends a stored page that links the older file.
#[test]
fn a_server_with_other_static_files_does_not_serve_the_stored_page() {
    run_test(async {
        TEST_SERIAL.hold().await;
        MAINTENANCE.hold_shared().await;
        let sheet_of = |html: &str| {
            html.split('"')
                .find(|part| part.starts_with("/static/css/base.css?v="))
                .expect("the page links base.css")
                .to_string()
        };
        let old = app_with_page_cache(300).await;
        let id = create_item(&old, "Before and after").await;
        let path = unique(&item_path(id));

        let overlay = tempfile::tempdir().expect("overlay");
        std::fs::create_dir_all(overlay.path().join("css")).expect("css");
        std::fs::write(overlay.path().join("css/base.css"), "body{color:#111}").expect("base.css");
        let upgraded = build_app(|c| {
            c.database_max_connections = 4;
            c.runtime.page_cache.ttl_secs = 300;
            c.runtime.edge_cache.max_age = 60;
            c.runtime.edge_cache.s_maxage = 600;
            c.runtime.static_dirs.push(overlay.path().to_path_buf());
        })
        .await;
        ensure_item_type(&upgraded).await;

        let stored = get(&old, &path).await;
        assert_eq!(marker(&stored).as_deref(), Some("miss"));
        let before = sheet_of(&body_string(stored).await);
        assert_eq!(marker(&get(&old, &path).await).as_deref(), Some("hit"));

        let first = get(&upgraded, &path).await;
        assert_eq!(first.status(), StatusCode::OK);
        assert_eq!(marker(&first).as_deref(), Some("miss"));
        let after = sheet_of(&body_string(first).await);
        assert_ne!(after, before, "the upgraded server links its own file");

        // Both keep serving their own, whichever stored last.
        for (app, sheet) in [(&old, &before), (&upgraded, &after)] {
            let hit = get(app, &path).await;
            assert_eq!(marker(&hit).as_deref(), Some("hit"));
            assert_eq!(&sheet_of(&body_string(hit).await), sheet);
        }
    });
}

// --- an account that is blocked or opened again ---

/// Whether a listing of profiles shows an account's depends on the account's
/// state, so a change of it evicts the listings of profiles, and of translations,
/// which may be of one. Every other listing stays: a site where people sign up
/// all day keeps its cache. Another change of the account leaves them all.
#[test]
fn a_blocked_account_evicts_the_listings_of_profiles_alone() {
    run_test(async {
        TEST_SERIAL.hold().await;
        MAINTENANCE.hold_shared().await;
        let app = app_with_page_cache(300).await;
        let mut paths = Vec::new();
        for (kinds, evicted) in [
            (serde_json::json!(["profile"]), true),
            (serde_json::json!(["content", "profile"]), true),
            (serde_json::json!(["translation"]), true),
            (serde_json::json!(["content"]), false),
        ] {
            let id = format!("bg11p14_{}", &Uuid::now_v7().simple().to_string()[16..]);
            let query = serde_json::from_value(serde_json::json!({
                "query_id": id, "label": "Listing", "description": null, "plugin": "core",
                "created": 0, "changed": 0,
                "definition": { "base_table": "item", "kinds": kinds },
                "display": { "items_per_page": 5 },
            }))
            .expect("a gather");
            app.state.gather().register_query(query).await.unwrap();
            let (db, owned) = (app.db.clone(), id.clone());
            common::defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM site_gather_query WHERE query_id = $1")
                    .bind(owned)
                    .execute(&db)
                    .await;
            });
            paths.push((unique(&format!("/it/gather/{id}")), evicted));
        }
        // The front page's, which is no saved gather.
        paths.push((unique("/it/"), false));
        let name = common::username("bg11p14_blocked");
        let id = app
            .state
            .users()
            .create(
                trovato_kernel::models::CreateUser {
                    name: name.clone(),
                    password: "test-password-123".to_string(),
                    mail: format!("{name}@example.com"),
                    display_name: String::new(),
                },
                &admin(),
                "admin",
            )
            .await
            .expect("an account")
            .id;
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(id)
                .execute(&db)
                .await;
        });
        // A page that refers to the profile, which names it by its id.
        let profile: Uuid =
            sqlx::query_scalar("SELECT id FROM item WHERE author_id = $1 AND kind = 4")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .expect("its profile");
        let referring = format!("bg11p14_ref_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let (state, owned) = (app.state.clone(), referring.clone());
        common::defer_cleanup(move || async move {
            for sql in [
                "DELETE FROM item WHERE type = $1",
                "DELETE FROM site_item_type WHERE type = $1",
                "DELETE FROM item_type WHERE type = $1",
            ] {
                let _ = sqlx::query(sql).bind(&owned).execute(state.db()).await;
            }
            state.content_types().invalidate(&owned);
        });
        let field = trovato_sdk::types::FieldDefinition::new(
            "field_person",
            trovato_sdk::types::FieldType::RecordReference("profile".to_string()),
        );
        app.state
            .content_types()
            .create(
                &referring,
                "Refers",
                None,
                serde_json::json!({ "fields": [field] }),
            )
            .await
            .expect("a type");
        let page = create_item(&app, "Refers to a profile").await;
        sqlx::query("UPDATE item SET type = $2, fields = jsonb_build_object('field_person', $3::text) WHERE id = $1")
            .bind(page)
            .bind(&referring)
            .bind(profile.to_string())
            .execute(&app.db)
            .await
            .expect("the page refers to it");
        app.state.items().invalidate(page);
        paths.push((item_path(page), true));
        drain(&app).await;
        for (what, input, changes) in [
            (
                "its time zone",
                serde_json::json!({ "timezone": "Europe/Rome" }),
                false,
            ),
            ("blocked", serde_json::json!({ "status": 0 }), true),
            ("opened", serde_json::json!({ "status": 1 }), true),
        ] {
            for (path, _) in &paths {
                get(&app, path).await;
                let stored = marker(&get(&app, path).await);
                assert_eq!(stored.as_deref(), Some("hit"), "{what}: {path}");
            }
            app.state
                .users()
                .update(id, serde_json::from_value(input).unwrap(), &admin())
                .await
                .expect(what);
            drain(&app).await;
            for (path, evicted) in &paths {
                let now = if changes && *evicted { "miss" } else { "hit" };
                let stored = marker(&get(&app, path).await);
                assert_eq!(stored.as_deref(), Some(now), "{what}: {path}");
            }
        }
    });
}
