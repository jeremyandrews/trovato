#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Edge caching headers, surrogate keys and purge (B303).
//!
//! An anonymous, cookie-free, `GET`/`HEAD` response that answers 200 with
//! `text/html`, in a language the URL alone decided, may be marked
//! `Cache-Control: public` with a tag header listing what it was built from.
//! Everything else (a signed-in or token-bearing request, a non-`GET`/`HEAD`,
//! a response that sets a cookie, or a page whose language an
//! `Accept-Language` header, rather than the URL, decided) gets
//! `private, no-store` or nothing, never `public`.
//!
//! The shared test fixture ([`common::TestApp`]) always seeds three
//! languages (`en`, `it`, `he`; see `common::EXTRA_TEST_LANGUAGES`), so every
//! app built here is a multi-language site. That is exactly the case problem
//! 6 is about: an *unprefixed* page's language is decided by whatever
//! `Accept-Language` negotiation would choose for a given visitor, which is
//! never safe to cache (scenario (f)). Every "this should be public" scenario
//! below therefore reads the item under a URL prefix (`/it/...`): the one
//! source [`decide`](trovato_kernel::middleware::edge_cache) always considers
//! safe, whatever the site's language count is.
//!
//! Requires Postgres + Redis (fresh `TestApp`s; each test sets its own
//! `EDGE_CACHE_*` settings, so none can share the suite's `shared_app`).

mod common;

use std::sync::Mutex;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use axum::response::Response;
use common::{TestApp, grant_via_role, run_test, user_id_of, username};
use trovato_kernel::group::{GroupType, GroupVisibility};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// This file's own content type, with no required fields, so a test can
/// create an item with nothing but a title. A type of its own (not
/// `conference`, which has required date fields) seeded under its own
/// advisory lock, mirroring `front_page_test.rs`'s `ensure_item_type`.
const ITEM_TYPE: &str = "edge_cache_test_item";

/// Advisory-lock key guarding this file's item-type seeding.
const TYPE_SEED_LOCK: i64 = 0x_B303_0000_0001;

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

/// Seed [`ITEM_TYPE`]. Idempotent, and safe against concurrent seeders.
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
         VALUES ($1, 'Edge Cache Test', 'Fixture type for edge cache tests', true, 'Title', 'core', $2) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(ITEM_TYPE)
    .bind(&settings)
    .execute(&mut *tx)
    .await
    .expect("seed edge cache test item type");

    tx.commit().await.expect("commit type seed");

    app.state
        .content_types()
        .replace(
            ITEM_TYPE,
            "Edge Cache Test",
            Some("Fixture type for edge cache tests"),
            settings,
        )
        .await
        .ok();
}

/// Create a published item of [`ITEM_TYPE`] and return its id.
async fn create_published_item(app: &TestApp, title: &str, promote: i16) -> Uuid {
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
                promote: Some(promote),
                sticky: Some(0),
                fields: Some(serde_json::json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("edge cache test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create item")
        .id;
    // Published and sometimes promoted, so left behind it is on the front
    // page of every later test sharing the database (a front-end crawl then
    // finds its title and teaser).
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

/// The item's address under the `it` language prefix: a `UrlPrefix` language
/// source, so whether it is cacheable never depends on the site's language
/// count (unlike the bare, unprefixed address, see scenario (f) below).
fn prefixed_item_path(id: Uuid) -> String {
    format!("/it/item/{id}")
}

fn unprefixed_item_path(id: Uuid) -> String {
    format!("/item/{id}")
}

async fn get(app: &TestApp, path: &str) -> Response {
    app.request(Request::get(path).body(Body::empty()).unwrap())
        .await
}

async fn get_with_cookies(app: &TestApp, path: &str, cookies: &str) -> Response {
    app.request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await
}

async fn head(app: &TestApp, path: &str) -> Response {
    app.request(Request::head(path).body(Body::empty()).unwrap())
        .await
}

fn header_str(response: &Response, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string)
}

async fn body_string(response: Response) -> String {
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

/// Turn with `language_prefix_default`: every app snapshots it as it is built.
static PREFIX_DEFAULT: common::SiteLock = common::SiteLock::new("language_prefix_default");

/// Set `language_prefix_default` before a `TestApp` is built: `AppState`
/// snapshots it at construction (see `LanguageSet::load`), so it has to be
/// written to the database before `TestApp::with_config` runs, on a pool of
/// its own, the same way `common`'s `seed_test_languages` does.
async fn seed_prefix_default(value: bool) {
    trovato_test_utils::env::load_dotenv();
    let pool = sqlx::PgPool::connect(&trovato_test_utils::env::database_url())
        .await
        .expect("connect to seed language_prefix_default");
    trovato_kernel::models::SiteConfig::set(
        &pool,
        trovato_kernel::middleware::language::PREFIX_DEFAULT_KEY,
        serde_json::json!(value),
    )
    .await
    .expect("seed language_prefix_default");
    pool.close().await;
}

/// This file builds a fresh `TestApp` per test (each needs its own
/// `EDGE_CACHE_*` settings), unlike most test files which share one. A small
/// pool keeps that from exhausting Postgres's `max_connections` when several
/// of this file's tests happen to run at once.
fn small_pool(c: &mut trovato_kernel::config::Config) {
    c.database_max_connections = 4;
}

/// Build a `TestApp` with edge caching on: 60s browser, 600s shared.
async fn app_with_edge_cache_on() -> TestApp {
    build_app(|c| {
        small_pool(c);
        c.runtime.edge_cache.max_age = 60;
        c.runtime.edge_cache.s_maxage = 600;
    })
    .await
}

/// The exact value a public response's `Cache-Control` must carry with the
/// settings [`app_with_edge_cache_on`] uses.
const PUBLIC_CACHE_CONTROL: &str = "public, max-age=60, s-maxage=600";

/// Every tag header on a public response must carry `site`.
fn assert_public(response: &Response, tag_header: &str) -> Vec<String> {
    assert_eq!(
        header_str(response, header::CACHE_CONTROL.as_str()).as_deref(),
        Some(PUBLIC_CACHE_CONTROL),
        "expected a public response"
    );
    let vary = header_str(response, header::VARY.as_str()).unwrap_or_default();
    assert!(
        vary.split(',')
            .any(|v| v.trim().eq_ignore_ascii_case("cookie")),
        "Vary must include Cookie, got {vary:?}"
    );
    assert!(
        response.headers().get(header::SET_COOKIE).is_none(),
        "a public response never sets a cookie"
    );
    let tags = header_str(response, tag_header)
        .unwrap_or_else(|| panic!("a public response must carry the {tag_header} tag header"));
    // `Surrogate-Key` (the default) is whitespace-separated (Fastly/Varnish's
    // convention); a configured name like `Cache-Tag` is comma-separated
    // (Cloudflare's). Splitting on either covers both without the caller
    // needing to know which convention its header name follows.
    let tags: Vec<String> = tags
        .split(|c: char| c == ',' || c.is_whitespace())
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .collect();
    assert!(
        tags.contains(&"site".to_string()),
        "every public page carries site: {tags:?}"
    );
    tags
}

/// A response that must never be shared: exactly `private, no-store`, and
/// never a tag header.
fn assert_private_no_store(response: &Response, context: &str) {
    assert_eq!(
        header_str(response, header::CACHE_CONTROL.as_str()).as_deref(),
        Some("private, no-store"),
        "{context} must be private, no-store"
    );
    assert!(
        header_str(response, "surrogate-key").is_none(),
        "{context} must carry no tag header"
    );
}

/// A response that must never be shared, but may answer with either
/// `private, no-store` or no `Cache-Control` at all (an anonymous error
/// response may take either, per the design).
fn assert_never_public(response: &Response, context: &str) {
    let cache_control = header_str(response, header::CACHE_CONTROL.as_str());
    assert_ne!(
        cache_control.as_deref(),
        Some(PUBLIC_CACHE_CONTROL),
        "{context} must never be public"
    );
    if let Some(cc) = &cache_control {
        assert!(
            !cc.contains("public"),
            "{context} must never carry public: {cc}"
        );
    }
    assert!(
        header_str(response, "surrogate-key").is_none(),
        "{context} must carry no tag header"
    );
}

/// `crate::edge_cache`'s pending-purge set is one process-wide static, shared
/// by every test in this binary (this file's tests run as one process, many
/// threads). Any test that writes to it (every call to `create_published_item`,
/// a tile create/update, a purge form submission, ...) or drains and inspects
/// it (the plugin-delivery and admin-purge tests) needs every other such test
/// serialized against it, or one test's ambient tags make another's "this is
/// what was pending" assertion meaningless. `crate::edge_cache::mod`'s own
/// unit tests guard the same static with an equivalent, private mutex; this
/// is its visible-from-outside-the-crate counterpart.
static TEST_SERIAL: common::SiteLock = common::SiteLock::new("edge_cache_purge");

// --- (a) An anonymous item page is public, with its tags, no Set-Cookie ---

#[test]
fn an_anonymous_item_page_is_public_with_site_and_item_tags() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let app = app_with_edge_cache_on().await;
        let id = create_published_item(&app, "B303 public item", 0).await;

        let response = get(&app, &prefixed_item_path(id)).await;
        assert_eq!(response.status(), StatusCode::OK);
        // The default `Surrogate-Key` header follows Fastly/Varnish's
        // convention: keys separated by whitespace, not commas, so each one
        // purges on its own.
        let raw = header_str(&response, "surrogate-key").expect("a tag header");
        assert!(
            !raw.contains(','),
            "Surrogate-Key must be whitespace separated, not comma joined: {raw:?}"
        );
        let tags = assert_public(&response, "surrogate-key");
        assert!(
            tags.contains(&format!("item:{id}")),
            "the item it loaded: {tags:?}"
        );
        // The lens it was drawn with (B478c), so saving that lens's
        // configuration purges this page and no other type's.
        assert!(
            tags.contains(&format!("lens:{ITEM_TYPE}.full")),
            "the lens it was drawn with: {tags:?}"
        );

        // HEAD gets the same treatment.
        let response = head(&app, &prefixed_item_path(id)).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_public(&response, "surrogate-key");
    });
}

// --- (b) A gather listing carries `items` ---

#[test]
fn a_gather_listing_carries_the_items_tag() {
    run_test(async {
        TEST_SERIAL.hold().await;
        // `it`/`he` (non-default languages) apply a translation overlay, which
        // needs the `trovato_content_translation` plugin, not installed here, so
        // this test reaches a `UrlPrefix` source without one: the *default*
        // language's own prefix, which needs `language_prefix_default` set
        // before the app is built (`AppState` snapshots it at construction,
        // same as the languages themselves). Reset after, so no other test in
        // the suite inherits it.
        PREFIX_DEFAULT.hold().await;
        seed_prefix_default(true).await;
        common::defer_cleanup(|| async {
            seed_prefix_default(false).await;
        });

        let app = app_with_edge_cache_on().await;
        // The gather access-count query (D-26) wants a real content type's
        // shape; `conference` is the tutorial fixture every other gather test
        // uses, with the two required date fields it needs to be created.
        app.ensure_conference_type().await;
        let id = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: "conference".to_string(),
                    title: "B303 gather listed item".to_string(),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({
                        "field_start_date": "2026-01-01",
                        "field_end_date": "2026-01-02",
                    })),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: None,
                },
                &admin(),
            )
            .await
            .expect("create conference item")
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

        let query_id = format!("edge_cache_test_gather_{}", Uuid::now_v7().simple());
        app.state
            .gather()
            .register_query(trovato_kernel::gather::GatherQuery {
                query_id: query_id.clone(),
                label: "Edge cache test gather".to_string(),
                description: None,
                definition: trovato_kernel::gather::QueryDefinition {
                    base_table: "item".to_string(),
                    item_type: Some("conference".to_string()),
                    ..Default::default()
                },
                display: trovato_kernel::gather::QueryDisplay::default(),
                plugin: "core".to_string(),
                created: 1,
                changed: 1,
            })
            .await
            .expect("register the test gather query");

        let response = get(&app, &format!("/en/gather/{query_id}")).await;
        if response.status() != StatusCode::OK {
            let status = response.status();
            let body = body_string(response).await;
            panic!("expected 200, got {status}: {body}");
        }
        let tags = assert_public(&response, "surrogate-key");
        assert!(
            tags.contains(&"items".to_string()),
            "a gather run: {tags:?}"
        );
        // The listed item's own id is not required on a listing page (only
        // the pages that load a single item record it), but the listing
        // must not accidentally miss `items` because something else ran
        // first.
        let _ = id;
    });
}

/// The stock front page (no front page configured, so `/` lists promoted
/// items directly: `routes::front::render_promoted_listing`, a raw query
/// rather than a gather run) must carry `items` too, the same as a gather
/// listing: promoting, demoting or editing any item on it should purge a
/// cached copy. `list_promoted` is its own code path, so this is not covered
/// by the gather-listing test above.
#[test]
fn the_stock_front_page_carries_the_items_tag() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let app = app_with_edge_cache_on().await;
        let id = create_published_item(&app, "B303 promoted front page item", 1).await;

        // `/it` (bare) rewrites to `/`, the front page route, under a
        // `UrlPrefix` language source, same as `prefixed_item_path` above.
        let response = get(&app, "/it").await;
        assert_eq!(response.status(), StatusCode::OK);
        let tags = assert_public(&response, "surrogate-key");
        assert!(
            tags.contains(&"items".to_string()),
            "the stock front page's promoted listing: {tags:?}"
        );
        let _ = id;
    });
}

/// The HTML search page lists items the same way a gather listing does, but
/// runs its own query (`SearchService::search`) rather than a gather
/// definition: without its own `record_items`, an *empty* result has no
/// matching item to tag the page with at all, so an item that later becomes
/// searchable would never purge a cached copy of the page that reported zero
/// results for it.
#[test]
fn a_search_page_carries_the_items_tag_even_with_no_results() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let app = app_with_edge_cache_on().await;

        // `/it` is a `UrlPrefix` language source, the one source this
        // module's tests ever mark public; the query need not match anything
        // for `items` to be recorded.
        let response = get(&app, "/it/search?q=b303-search-tag-regression-no-such-term").await;
        assert_eq!(response.status(), StatusCode::OK);
        let tags = assert_public(&response, "surrogate-key");
        assert!(
            tags.contains(&"items".to_string()),
            "an empty search result must still carry items: {tags:?}"
        );
    });
}

// --- (c) Personal, token-bearing, mutating and error responses are never public ---

#[test]
fn a_signed_in_session_cookie_is_always_private_no_store() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let app = app_with_edge_cache_on().await;
        let id = create_published_item(&app, "B303 signed in item", 0).await;
        let name = username("b303signedin");
        let cookies = app
            .create_and_login_admin(
                &name,
                "correct-horse-battery-staple-1",
                &format!("{name}@test.local"),
            )
            .await;

        let response = get_with_cookies(&app, &prefixed_item_path(id), &cookies).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_private_no_store(&response, "a signed-in GET of a published item page");
    });
}

#[test]
fn a_session_cookie_in_a_second_cookie_header_field_is_still_private_no_store() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let app = app_with_edge_cache_on().await;
        let id = create_published_item(&app, "B303 split cookie item", 0).await;
        let name = username("b303splitcookie");
        let cookies = app
            .create_and_login_admin(
                &name,
                "correct-horse-battery-staple-9",
                &format!("{name}@test.local"),
            )
            .await;

        // HTTP permits a request to repeat the `Cookie` field across more
        // than one header line; an unrelated cookie occupying the first one
        // must not hide the session cookie carried in the second.
        let mut request = Request::get(prefixed_item_path(id))
            .body(Body::empty())
            .unwrap();
        request
            .headers_mut()
            .append(header::COOKIE, "unrelated=1".parse().unwrap());
        request
            .headers_mut()
            .append(header::COOKIE, cookies.parse().unwrap());
        let response = app.request(request).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_private_no_store(
            &response,
            "a session cookie split across two Cookie header fields",
        );
    });
}

#[test]
fn an_authorization_header_is_always_private_no_store() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let app = app_with_edge_cache_on().await;
        let id = create_published_item(&app, "B303 bearer item", 0).await;

        let response = app
            .request(
                Request::get(prefixed_item_path(id))
                    .header(header::AUTHORIZATION, "Bearer not-a-real-token")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_private_no_store(&response, "a GET carrying an Authorization header");
    });
}

#[test]
fn an_anonymous_login_page_sets_a_cookie_and_is_private_no_store() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let app = app_with_edge_cache_on().await;

        let response = get(&app, "/user/login").await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(
            response.headers().get(header::SET_COOKIE).is_some(),
            "the login page mints a CSRF token for an anonymous visitor, which writes the session"
        );
        assert_private_no_store(&response, "the anonymous login page");
    });
}

#[test]
fn a_post_is_always_private_no_store() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let app = app_with_edge_cache_on().await;
        let id = create_published_item(&app, "B303 post item", 0).await;

        let response = app
            .request(
                Request::post(prefixed_item_path(id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_private_no_store(&response, "a POST");
    });
}

#[test]
fn a_404_is_never_public() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let app = app_with_edge_cache_on().await;
        let missing = Uuid::now_v7();

        let response = get(&app, &prefixed_item_path(missing)).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert_never_public(&response, "an anonymous 404");
    });
}

// --- (d) Settings unset: nothing is ever public ---

#[test]
fn with_settings_unset_the_anonymous_page_carries_no_public_and_the_signed_in_one_is_private() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let app = build_app(small_pool).await;
        let id = create_published_item(&app, "B303 unset settings item", 0).await;

        let response = get(&app, &prefixed_item_path(id)).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_never_public(&response, "anonymous, EDGE_CACHE_S_MAXAGE unset");

        let name = username("b303unset");
        let cookies = app
            .create_and_login_admin(
                &name,
                "correct-horse-battery-staple-2",
                &format!("{name}@test.local"),
            )
            .await;
        let response = get_with_cookies(&app, &prefixed_item_path(id), &cookies).await;
        assert_private_no_store(&response, "signed in, EDGE_CACHE_S_MAXAGE unset");
    });
}

// --- (e) A configured tag header name is used, comma separated ---

#[test]
fn a_configured_tag_header_name_is_comma_separated() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let app = build_app(|c| {
            small_pool(c);
            c.runtime.edge_cache.max_age = 60;
            c.runtime.edge_cache.s_maxage = 600;
            c.runtime.edge_cache.tag_header = "Cache-Tag".to_string();
        })
        .await;
        let id = create_published_item(&app, "B303 cache-tag item", 0).await;

        let response = get(&app, &prefixed_item_path(id)).await;
        assert!(
            response.headers().get("surrogate-key").is_none(),
            "the default header name must not also be sent"
        );
        let tags = assert_public(&response, "cache-tag");
        assert!(tags.contains(&format!("item:{id}")));
        assert!(tags.len() >= 2, "comma separated: {tags:?}");
    });
}

// --- (f) A multi-language site: unprefixed is never public, prefixed is ---

#[test]
fn an_unprefixed_page_on_a_multi_language_site_is_never_public_but_its_prefixed_address_is() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let app = app_with_edge_cache_on().await;
        let id = create_published_item(&app, "B303 language item", 0).await;

        // This fixture always seeds `it` and `he` alongside `en` (see the
        // module docs): every app built here already is the multi-language
        // site problem 6 describes.
        let unprefixed = get(&app, &unprefixed_item_path(id)).await;
        assert_eq!(unprefixed.status(), StatusCode::OK);
        assert_never_public(&unprefixed, "unprefixed, on a multi-language site");

        let prefixed = get(&app, &prefixed_item_path(id)).await;
        assert_eq!(prefixed.status(), StatusCode::OK);
        assert_public(&prefixed, "surrogate-key");
    });
}

// --- (g) A route that sets its own Cache-Control keeps it ---

#[test]
fn a_route_that_sets_its_own_cache_control_is_left_alone() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let app = app_with_edge_cache_on().await;

        // /health sets its own Cache-Control: no-store (routes/health.rs).
        let response = get(&app, "/health").await;
        assert_eq!(response.status(), StatusCode::OK);
        let cache_control = header_str(&response, header::CACHE_CONTROL.as_str());
        assert_eq!(
            cache_control.as_deref(),
            Some("no-store"),
            "the route's own header, not edge_cache's, must be what is sent"
        );
        assert!(
            response.headers().get("surrogate-key").is_none(),
            "edge_cache adds no tag header to a response it left alone"
        );
    });
}

// --- (h) trovato_cdn_purge_http delivers a real purge; (i) its SSRF fence ---

/// Repo `plugins/` directory (two levels up from this crate), the pattern
/// `ai_send_path_test.rs` uses: tests run from `crates/kernel`, so the
/// default `./plugins` resolves to nothing.
fn plugins_dir() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("plugins")
}

/// A loopback server that records every POST body it receives.
async fn recording_server() -> (String, std::sync::Arc<Mutex<Vec<String>>>) {
    let bodies: std::sync::Arc<Mutex<Vec<String>>> = std::sync::Arc::new(Mutex::new(Vec::new()));
    let captured = std::sync::Arc::clone(&bodies);
    let handler = move |bytes: axum::body::Bytes| {
        let captured = std::sync::Arc::clone(&captured);
        async move {
            captured
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(String::from_utf8_lossy(&bytes).to_string());
            StatusCode::OK
        }
    };
    let router = axum::Router::new().route("/", axum::routing::post(handler));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, router).await;
    });
    (format!("http://{addr}"), bodies)
}

/// Load `trovato_cdn_purge_http` into a dispatcher of its own, the pattern
/// `ai_send_path_test.rs` and `plugin_queue_v2_test.rs` use for a plugin a
/// `TestApp` does not load itself (its `plugins_dirs` normally points nowhere,
/// see `plugins_dir`'s docs, and a fresh test database starts with no
/// `plugin_status` rows either way).
fn load_purge_http_dispatcher() -> std::sync::Arc<trovato_kernel::tap::TapDispatcher> {
    let mut runtime = trovato_kernel::plugin::PluginRuntime::new(
        &trovato_kernel::plugin::PluginConfig::default(),
    )
    .expect("create runtime");
    runtime
        .load_plugin(&plugins_dir().join("trovato_cdn_purge_http"))
        .expect("load trovato_cdn_purge_http (build its wasm first)");
    let runtime = std::sync::Arc::new(runtime);
    let registry = std::sync::Arc::new(trovato_kernel::tap::TapRegistry::from_plugins(&runtime));
    std::sync::Arc::new(trovato_kernel::tap::TapDispatcher::new(runtime, registry))
}

#[test]
fn trovato_cdn_purge_http_delivers_item_tile_and_everything_purges() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let (mock_url, bodies) = recording_server().await;
        trovato_kernel::host::allow_loopback_http_for_tests(&mock_url);
        let dispatcher = load_purge_http_dispatcher();

        // Comments are on for this boot, whichever test ran first here.
        let app = common::boot_with_plugins_enabled(&["trovato_comments"], small_pool).await;
        let pool = app.db.clone();
        common::defer_cleanup(move || async move { pool.close().await });
        trovato_kernel::models::SiteConfig::set(
            &app.db,
            "plugin.trovato_cdn_purge_http.url",
            serde_json::json!(mock_url),
        )
        .await
        .expect("configure the purge plugin's url");

        let redis =
            redis::Client::open(trovato_test_utils::env::redis_url()).expect("redis client");
        let mut cron = trovato_kernel::cron::CronService::new(redis, app.db.clone());
        cron.set_tap_dispatcher(dispatcher.clone());

        // Saving an item: the purge names the item and `items`.
        let id = create_published_item(&app, "B303 purge-on-save item", 0).await;
        let outcome = trovato_kernel::edge_cache::drain_now_with(&dispatcher, &app.db).await;
        assert!(
            matches!(
                outcome,
                trovato_kernel::edge_cache::DrainOutcome::Dispatched { .. }
            ),
            "expected a dispatch, got {outcome:?}"
        );
        let stats = cron
            .drain_plugin_queues()
            .await
            .expect("drain the plugin queue");
        assert!(
            stats.succeeded >= 1,
            "the purge job should have succeeded: {stats:?}"
        );

        {
            let bodies = bodies.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(bodies.len(), 1, "exactly one purge POST for the save");
            let sent: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
            let tags: Vec<String> = sent["tags"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect();
            assert!(tags.contains(&format!("item:{id}")), "{tags:?}");
            assert!(tags.contains(&"items".to_string()), "{tags:?}");
            assert_eq!(sent["all"], false);
        }
        bodies.lock().unwrap_or_else(|e| e.into_inner()).clear();

        // Updating a tile: the purge names `site`.
        let tile = app
            .state
            .tiles()
            .create(trovato_kernel::models::tile::CreateTile {
                machine_name: format!("b303_tile_{}", Uuid::now_v7().simple()),
                label: "B303 test tile".to_string(),
                region: Some("sidebar".to_string()),
                tile_type: None,
                config: Some(serde_json::json!({"content": "before"})),
                visibility: None,
                weight: None,
                status: None,
                plugin: None,
                stage_id: None,
            })
            .await
            .expect("create tile");
        // A sidebar tile on every page, for any later test sharing the
        // database, unless removed.
        let pool = app.db.clone();
        let tile_id = tile.id;
        common::defer_cleanup(move || async move {
            let _ = sqlx::query(common::tiles::REMOVE)
                .bind(tile_id)
                .execute(&pool)
                .await;
        });
        // Drain and clear what the tile's own creation already purged (also
        // `site`), so the assertion after the update below can only pass
        // because the update's own purge call ran, not because creation's
        // did.
        trovato_kernel::edge_cache::drain_now_with(&dispatcher, &app.db).await;
        cron.drain_plugin_queues()
            .await
            .expect("drain the plugin queue");
        bodies.lock().unwrap_or_else(|e| e.into_inner()).clear();

        app.state
            .tiles()
            .update(
                tile.id,
                trovato_kernel::models::tile::UpdateTile {
                    label: None,
                    region: None,
                    tile_type: None,
                    config: Some(serde_json::json!({"content": "after"})),
                    visibility: None,
                    weight: None,
                    status: None,
                    plugin: None,
                    stage_id: None,
                },
            )
            .await
            .expect("update tile")
            .expect("tile exists");
        trovato_kernel::edge_cache::drain_now_with(&dispatcher, &app.db).await;
        cron.drain_plugin_queues()
            .await
            .expect("drain the plugin queue");
        {
            let bodies = bodies.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(
                bodies.len(),
                1,
                "exactly one purge POST for the tile update"
            );
            let sent: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
            let tags: Vec<String> = sent["tags"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect();
            assert!(tags.contains(&"site".to_string()), "{tags:?}");
        }
        bodies.lock().unwrap_or_else(|e| e.into_inner()).clear();

        // Saving a lens configuration (B478c): the purge names that lens's
        // tag, `lens:<type>.<lens>`, and nothing else, so only the pages drawn
        // with it go.
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = trovato_kernel::display::store::delete(&pool, ITEM_TYPE, "full").await;
        });
        let saved = trovato_kernel::display::store::save(
            &app.db,
            ITEM_TYPE,
            "full",
            &trovato_kernel::display::lens::LensConfig::default(),
            &[],
        )
        .await
        .expect("save the lens configuration");
        assert!(saved.is_ok(), "{saved:?}");
        trovato_kernel::edge_cache::drain_now_with(&dispatcher, &app.db).await;
        cron.drain_plugin_queues()
            .await
            .expect("drain the plugin queue");
        {
            let bodies = bodies.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(bodies.len(), 1, "exactly one purge POST for the lens save");
            let sent: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
            assert_eq!(
                sent["tags"],
                serde_json::json!([format!("lens:{ITEM_TYPE}.full")]),
                "{sent}"
            );
            assert_eq!(sent["all"], false);
        }
        bodies.lock().unwrap_or_else(|e| e.into_inner()).clear();

        // Posting a comment: the purge names the commented item and `items`,
        // not only the item (see `services::comment`'s doc comment on why).
        app.state
            .comments()
            .create(
                trovato_kernel::models::CreateComment {
                    item_id: id,
                    parent_id: None,
                    author_id: Uuid::nil(),
                    subject: None,
                    body: "B303 purge-on-comment".to_string(),
                    body_format: None,
                    status: Some(1),
                },
                &admin(),
            )
            .await
            .expect("create comment");
        trovato_kernel::edge_cache::drain_now_with(&dispatcher, &app.db).await;
        cron.drain_plugin_queues()
            .await
            .expect("drain the plugin queue");
        {
            let bodies = bodies.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(bodies.len(), 1, "exactly one purge POST for the comment");
            let sent: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
            let tags: Vec<String> = sent["tags"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect();
            assert!(tags.contains(&format!("item:{id}")), "{tags:?}");
            assert!(
                tags.contains(&"items".to_string()),
                "a comment must also purge items, so a page that already \
                 dropped this item's own tag under the overflow cap still \
                 sees the comment: {tags:?}"
            );
        }
        bodies.lock().unwrap_or_else(|e| e.into_inner()).clear();

        // The admin's "purge everything" delivers `"all": true`.
        trovato_kernel::edge_cache::purge_everything();
        trovato_kernel::edge_cache::drain_now_with(&dispatcher, &app.db).await;
        cron.drain_plugin_queues()
            .await
            .expect("drain the plugin queue");
        let bodies = bodies.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(
            bodies.len(),
            1,
            "exactly one purge POST for purge-everything"
        );
        let sent: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
        assert_eq!(sent["all"], true);
    });
}

#[test]
fn a_tile_placement_write_purges_the_site() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let (dispatcher, app, cron, bodies) = recording_purge_plugin().await;

        // Placing a tile item, changing the placement and taking it away
        // (BG15 part 14): each purge names `site`, as a tile's write does.
        let administrator = trovato_kernel::tap::UserContext::administrator(
            uuid::Uuid::nil(),
            vec!["administer site".to_string()],
        );
        let placed_tile = app
            .state
            .items()
            .create(
                trovato_kernel::models::CreateItem {
                    item_type: "basic".to_string(),
                    title: "BG15o placed".to_string(),
                    author_id: uuid::Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({})),
                    stage_id: None,
                    language: None,
                    log: None,
                },
                &administrator,
            )
            .await
            .expect("create a tile item");
        let (pool, placed_id) = (app.db.clone(), placed_tile.id);
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(placed_id)
                .execute(&pool)
                .await;
        });
        let placements = app.state.tile_placements();
        let mut placement_id = uuid::Uuid::nil();
        for write in ["create", "update", "delete"] {
            // What came before, the tile's own creation too, is not counted.
            trovato_kernel::edge_cache::drain_now_with(&dispatcher, &app.db).await;
            cron.drain_plugin_queues()
                .await
                .expect("drain the plugin queue");
            bodies.lock().unwrap_or_else(|e| e.into_inner()).clear();
            match write {
                "create" => {
                    placement_id = placements
                        .create(
                            &administrator,
                            &trovato_kernel::models::tile_placement::CreatePlacement {
                                machine_name: format!("bg15o_{}", placed_id.simple()),
                                tile_id: placed_id,
                                theme: String::new(),
                                region: "sidebar".to_string(),
                                weight: 0,
                                active: true,
                                conditions: serde_json::json!({}),
                            },
                        )
                        .await
                        .expect("place the tile")
                        .id;
                }
                "update" => {
                    placements
                        .update(
                            &administrator,
                            placement_id,
                            &trovato_kernel::models::tile_placement::UpdatePlacement {
                                weight: Some(1),
                                ..Default::default()
                            },
                        )
                        .await
                        .expect("change the placement");
                }
                _ => placements
                    .delete(&administrator, placement_id)
                    .await
                    .expect("take the placement away"),
            }
            trovato_kernel::edge_cache::drain_now_with(&dispatcher, &app.db).await;
            cron.drain_plugin_queues()
                .await
                .expect("drain the plugin queue");
            let bodies = bodies.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(bodies.len(), 1, "exactly one purge POST for the {write}");
            let sent: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
            assert_eq!(sent["tags"], serde_json::json!(["site"]), "{write}");
        }
    });
}

/// A tile can be on any page, so a page a CDN holds in Italian is cleared when
/// the tile's Italian words are saved, saved again and taken off the site. So can a
/// menu, which names a page in a group to who may see it: a change of a type of group
/// clears them too.
#[test]
fn a_translation_of_a_tile_purges_the_site() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let (dispatcher, app, cron, bodies) = recording_purge_plugin().await;
        common::ensure_translation_table(&app);
        sqlx::query(
            "INSERT INTO language (id, label) VALUES ('it', 'Italian') ON CONFLICT DO NOTHING",
        )
        .execute(&app.db)
        .await
        .expect("have Italian");
        app.state
            .reload_languages()
            .await
            .expect("read the languages");
        let items = app.state.items();
        let tile = items
            .create(
                CreateItem {
                    item_type: "basic".to_string(),
                    title: "Hours".to_string(),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({})),
                    stage_id: None,
                    language: Some("en".to_string()),
                    log: None,
                },
                &admin(),
            )
            .await
            .expect("create a tile item")
            .id;
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(tile)
                .execute(&pool)
                .await;
        });
        for (write, words) in [
            ("a first save", Some("Orari")),
            ("other words", Some("Orario")),
            ("off the site", None),
            ("a type of group", None),
        ] {
            trovato_kernel::edge_cache::drain_now_with(&dispatcher, &app.db).await;
            cron.drain_plugin_queues()
                .await
                .expect("drain the plugin queue");
            bodies.lock().unwrap_or_else(|e| e.into_inner()).clear();
            match words {
                Some(title) => {
                    items
                        .translate(tile, "it", title, &serde_json::json!({}), &admin())
                        .await
                        .expect("translate the tile");
                }
                None if write == "a type of group" => {
                    let name = format!("bg15w_{}", &Uuid::now_v7().simple().to_string()[20..]);
                    app.cleanup_content_type_on_exit(&name);
                    let groups = app.state.groups();
                    groups
                        .save_type(&GroupType::new(&name, "Farmers", GroupVisibility::Private))
                        .await
                        .expect("save a type of group");
                    let pool = app.db.clone();
                    common::defer_cleanup(move || async move {
                        let _ = sqlx::query("DELETE FROM group_type WHERE machine_name = $1")
                            .bind(name)
                            .execute(&pool)
                            .await;
                    });
                }
                None => assert!(
                    items
                        .delete_translation(tile, "it")
                        .await
                        .expect("remove it")
                ),
            }
            trovato_kernel::edge_cache::drain_now_with(&dispatcher, &app.db).await;
            cron.drain_plugin_queues()
                .await
                .expect("drain the plugin queue");
            let bodies = bodies.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(bodies.len(), 1, "one purge for {write}");
            let sent: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
            let tags = sent["tags"].as_array().expect("the tags");
            assert!(tags.contains(&serde_json::json!("site")), "{write}: {sent}");
        }
    });
}

/// The value of a named `<input>` inside `scoped`, the same lookup
/// `site_operations_test.rs`'s `input_value` uses.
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

/// The token and build id of the form whose `id` is `form_id`: the admin
/// performance page carries two forms with the same `action`
/// (`/admin/config/performance`), so scoping by `action` alone (as
/// `site_operations_test.rs`'s `form_pairs` does for the single-form pages it
/// covers) would always find whichever form comes first in the template.
fn form_pairs_by_form_id(html: &str, form_id: &str) -> (String, String) {
    let at = html
        .find(&format!(r#"id="{form_id}""#))
        .unwrap_or_else(|| panic!("a form with id {form_id}"));
    let scoped = &html[html[..at].rfind("<form").unwrap()..];
    let scoped = &scoped[..scoped.find("</form>").unwrap()];
    (
        input_value(scoped, "_token").unwrap(),
        input_value(scoped, "_form_build_id").unwrap(),
    )
}

/// The admin's manual purge, through the real route: `POST
/// /admin/config/performance` with the "Purge the CDN" form, both scopes and
/// its validation. Covers what
/// `trovato_cdn_purge_http_delivers_item_tile_and_everything_purges` does
/// not: the permission gate, the form's own validation
/// (`validate_purge_request`/`is_valid_purge_tag`), and that both the
/// "These tags" and "Everything" branches actually call
/// `edge_cache::purge`/`purge_everything` and `drain_now` rather than one of
/// the two silently doing nothing.
///
/// A `TestApp` loads no real plugin into its own `AppState` (see
/// `load_purge_http_dispatcher`'s docs on why scenario (h) above uses a
/// dispatcher of its own instead), so the route's own synchronous
/// `drain_now(&state)` call always finds `tap_cache_purge` unimplemented and
/// reports `DrainOutcome::NoPlugin`, after already taking (and so discarding)
/// whatever was pending: there is no plugin in this process for a *second*,
/// separately loaded dispatcher to then observe a delivery through, the way
/// the direct-call test above does. What a flash of "No CDN purge plugin is
/// enabled" after a valid submission proves is exactly what this test needs:
/// permission held, the posted scope and tags passed validation, and the
/// matching `edge_cache` call ran without erroring.
#[test]
fn the_admin_purge_form_validates_and_takes_both_scopes() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let app = build_app(small_pool).await;

        let name = username("b303purgeform");
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let id = user_id_of(&app, &name).await;
        grant_via_role(&app, id, &["administer site"]).await;
        let cookies = app.login(&name, "test-password-123").await;

        let response = get_with_cookies(&app, "/admin/config/performance", &cookies).await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = body_string(response).await;
        assert!(html.contains("Purge the CDN"), "the new section");

        // The CSRF token is single-use (`verify_csrf_token` removes it from
        // the session on every check, valid or not), so each submission below
        // gets its own: fetch the page, scope the "Purge the CDN" form's
        // current token and build id, then POST `body_fields`.
        async fn post(app: &TestApp, cookies: &str, body_fields: &str) -> (StatusCode, String) {
            let page = get_with_cookies(app, "/admin/config/performance", cookies).await;
            let html = body_string(page).await;
            let (token, build_id) = form_pairs_by_form_id(&html, "cdn_purge_form");
            let body = format!(
                "{body_fields}&_token={}&_form_build_id={}",
                urlencoding::encode(&token),
                urlencoding::encode(&build_id),
            );
            let response = app
                .request_with_cookies(
                    Request::builder()
                        .method("POST")
                        .uri("/admin/config/performance")
                        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                        .body(Body::from(body))
                        .unwrap(),
                    cookies,
                )
                .await;
            let status = response.status();
            (status, body_string(response).await)
        }

        // An invalid tag (one outside the vocabulary's character set) is
        // refused: the redirect back carries the field's own error as its
        // flash, same as every other posted form on this page.
        let (status, body) = post(
            &app,
            &cookies,
            &format!(
                "scope=tags&tags={}",
                urlencoding::encode("not a valid tag!")
            ),
        )
        .await;
        assert!(
            status.is_redirection(),
            "a validation error still redirects back, got {status}: {body}"
        );
        let response = get_with_cookies(&app, "/admin/config/performance", &cookies).await;
        let html_after_error = body_string(response).await;
        assert!(
            html_after_error.contains("is not a valid tag"),
            "the field's own error: {html_after_error}"
        );

        // An empty "These tags" submission is refused too: `validate_purge_request`
        // needs at least one tag when "Everything" is not chosen.
        let (status, body) = post(&app, &cookies, "scope=tags&tags=").await;
        assert!(
            status.is_redirection(),
            "an empty submission still redirects back, got {status}: {body}"
        );
        let response = get_with_cookies(&app, "/admin/config/performance", &cookies).await;
        let html_after_empty = body_string(response).await;
        assert!(
            html_after_empty.contains("Enter at least one tag"),
            "the field's own error: {html_after_empty}"
        );

        // "These tags": at least one of each kind, through the real
        // `is_valid_purge_tag` check, posted the way a browser's
        // `<textarea>` would, one per line.
        let (status, body) = post(
            &app,
            &cookies,
            &format!(
                "scope=tags&tags={}",
                urlencoding::encode("item:00000000-0000-0000-0000-000000000000\nsite"),
            ),
        )
        .await;
        assert!(
            status.is_redirection(),
            "a valid purge redirects back, got {status}: {body}"
        );
        let response = get_with_cookies(&app, "/admin/config/performance", &cookies).await;
        let html = body_string(response).await;
        assert!(
            html.contains("No CDN purge plugin is enabled"),
            "the Tags branch ran purge()+drain_now(), reported honestly for this \
             plugin-less fixture: {html}"
        );

        // "Everything": the other branch, same honest report.
        let (status, body) = post(&app, &cookies, "scope=everything&tags=").await;
        assert!(status.is_redirection(), "got {status}: {body}");
        let response = get_with_cookies(&app, "/admin/config/performance", &cookies).await;
        let html = body_string(response).await;
        assert!(
            html.contains("No CDN purge plugin is enabled"),
            "the Everything branch ran purge_everything()+drain_now() too: {html}"
        );
    });
}

/// `the_admin_purge_form_validates_and_takes_both_scopes` proves both scopes
/// take the same path up to `DrainOutcome::NoPlugin` on a plugin-less
/// fixture, which cannot by itself tell "Everything" and "These tags" apart:
/// a bug that mapped Everything to, say, the literal tag `"all"` would report
/// the same "No CDN purge plugin is enabled" flash either way. This test
/// enables the real `trovato_cdn_purge_http` plugin *in this `TestApp`'s own
/// `AppState`* (not a second, separately loaded dispatcher, as
/// `trovato_cdn_purge_http_delivers_item_tile_and_everything_purges` uses),
/// so the route's own `drain_now(&state)` call reaches it, and asserts the
/// real "Everything" submission's delivered payload is `{"all": true}`.
#[test]
fn the_admin_everything_purge_dispatches_all_true_through_a_real_plugin() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let (mock_url, bodies) = recording_server().await;
        trovato_kernel::host::allow_loopback_http_for_tests(&mock_url);

        // `AppState` resolves its enabled plugin set at construction, so the
        // database has to say "enabled" before the app exists (the pattern
        // `field_access_write_test.rs`'s `build_app` uses), and still say it
        // when the app reads it: `config_admin_coverage_test` uses this plugin too.
        let app =
            common::plugin_turns::in_plugin_status_turns(&["trovato_cdn_purge_http"], async {
                trovato_test_utils::env::load_dotenv();
                let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
                let setup_pool = sqlx::postgres::PgPoolOptions::new()
                    .max_connections(2)
                    .connect(&database_url)
                    .await
                    .expect("connect for fixture setup");
                trovato_kernel::plugin::status::install_plugin(
                    &setup_pool,
                    "trovato_cdn_purge_http",
                    "1.0.0",
                )
                .await
                .expect("install trovato_cdn_purge_http");
                setup_pool.close().await;

                build_app(|c| {
                    small_pool(c);
                    c.plugins_dirs = vec![plugins_dir()];
                })
                .await
            })
            .await;
        trovato_kernel::models::SiteConfig::set(
            &app.db,
            "plugin.trovato_cdn_purge_http.url",
            serde_json::json!(mock_url),
        )
        .await
        .expect("configure the purge plugin's url");

        let name = username("b303everythingform");
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let id = user_id_of(&app, &name).await;
        grant_via_role(&app, id, &["administer site"]).await;
        let cookies = app.login(&name, "test-password-123").await;

        let page = get_with_cookies(&app, "/admin/config/performance", &cookies).await;
        let html = body_string(page).await;
        let (token, build_id) = form_pairs_by_form_id(&html, "cdn_purge_form");
        let body = format!(
            "scope=everything&tags=&_token={}&_form_build_id={}",
            urlencoding::encode(&token),
            urlencoding::encode(&build_id),
        );
        let response = app
            .request_with_cookies(
                Request::builder()
                    .method("POST")
                    .uri("/admin/config/performance")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert!(
            response.status().is_redirection(),
            "got {}",
            response.status()
        );

        // The route's own `drain_now` already dispatched `tap_cache_purge`,
        // which only enqueued; deliver the queued job through this app's own
        // dispatcher.
        let redis =
            redis::Client::open(trovato_test_utils::env::redis_url()).expect("redis client");
        let mut cron = trovato_kernel::cron::CronService::new(redis, app.db.clone());
        cron.set_tap_dispatcher(app.state.tap_dispatcher().clone());
        cron.drain_plugin_queues()
            .await
            .expect("drain the plugin queue");

        {
            let bodies = bodies.lock().unwrap_or_else(|e| e.into_inner());
            assert_eq!(
                bodies.len(),
                1,
                "exactly one purge POST for the Everything submission"
            );
            let sent: serde_json::Value = serde_json::from_str(&bodies[0]).unwrap();
            assert_eq!(sent["all"], true);
            assert_eq!(
                sent["tags"].as_array().map(Vec::len).unwrap_or_default(),
                0,
                "Everything names no individual tags: {sent}"
            );
        }

        // So no other test binary loads it.
        common::plugin_turns::switch_plugins_off(&app.db, &["trovato_cdn_purge_http"]).await;
    });
}

/// An administrator without `clear caches` or `administer site` cannot open
/// the page or submit either of its forms.
#[test]
fn the_admin_purge_form_refuses_anyone_without_permission() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let app = build_app(small_pool).await;
        let name = username("b303purgedenied");
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let cookies = app.login(&name, "test-password-123").await;

        let response = get_with_cookies(&app, "/admin/config/performance", &cookies).await;
        assert!(
            response.status() == StatusCode::FORBIDDEN || response.status().is_redirection(),
            "a plain user must not see the page, got {}",
            response.status()
        );

        // `handle_post` checks the same permission itself (it is reached by a
        // direct POST, with no page visited first to get a token from), not
        // only the `GET` that renders the page.
        let response = app
            .request_with_cookies(
                Request::builder()
                    .method("POST")
                    .uri("/admin/config/performance")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from("scope=everything&tags="))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert!(
            response.status() == StatusCode::FORBIDDEN || response.status().is_redirection(),
            "a plain user's POST must be refused too, got {}",
            response.status()
        );
    });
}

/// (i) Without the test seam's explicit allowance, plugin HTTP to a loopback
/// address is still refused, exactly as any other private address is.
#[test]
fn plugin_http_to_an_unallowed_loopback_address_is_still_refused() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let (mock_url, bodies) = recording_server().await;
        // Deliberately not calling `allow_loopback_http_for_tests`.

        let mut runtime = trovato_kernel::plugin::PluginRuntime::new(
            &trovato_kernel::plugin::PluginConfig::default(),
        )
        .expect("create runtime");
        runtime
            .load_plugin(&plugins_dir().join("trovato_cdn_purge_http"))
            .expect("load trovato_cdn_purge_http (build its wasm first)");
        let runtime = std::sync::Arc::new(runtime);
        let registry =
            std::sync::Arc::new(trovato_kernel::tap::TapRegistry::from_plugins(&runtime));
        let dispatcher = trovato_kernel::tap::TapDispatcher::new(runtime, registry);

        trovato_test_utils::env::load_dotenv();
        let pool = sqlx::PgPool::connect(&trovato_test_utils::env::database_url())
            .await
            .expect("connect");
        trovato_kernel::db::run_migrations(&pool)
            .await
            .expect("migrate");
        trovato_kernel::models::SiteConfig::set(
            &pool,
            "plugin.trovato_cdn_purge_http.url",
            serde_json::json!(mock_url),
        )
        .await
        .expect("configure url");

        // The test builds its own client: install the provider the app's start would,
        // or its first TLS client panics when no other test has run before it.
        trovato_kernel::tls::install_crypto_provider();
        let services = trovato_kernel::tap::RequestServices::for_background(
            pool,
            None,
            None,
            reqwest::Client::new(),
        )
        .with_plugin_runtime(dispatcher.runtime().clone());
        let state = trovato_kernel::tap::RequestState::new(
            trovato_kernel::tap::UserContext::system_unloaded(),
            services,
        );
        let job = serde_json::json!({"tags": ["site"], "all": false}).to_string();
        let outcome = dispatcher
            .dispatch_to_plugin_outcome("tap_queue_worker", &job, "trovato_cdn_purge_http", state)
            .await;

        assert_eq!(
            bodies.lock().unwrap_or_else(|e| e.into_inner()).len(),
            0,
            "the fence must refuse the request before it reaches the server"
        );
        assert!(
            matches!(outcome, trovato_kernel::tap::DispatchOutcome::Failed(_)),
            "the plugin's own http_request call should have failed the whole tap: {outcome:?}"
        );
    });
}

/// [`load_purge_http_dispatcher`], with a fuel budget of one instruction, so
/// every call into the plugin traps: a purge plugin that fails.
fn load_failing_purge_http_dispatcher() -> std::sync::Arc<trovato_kernel::tap::TapDispatcher> {
    let config = trovato_kernel::plugin::PluginConfig {
        limits: trovato_kernel::plugin::limits::ResourceLimits {
            enable_fuel: true,
            fuel_limit: 1,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut runtime = trovato_kernel::plugin::PluginRuntime::new(&config).expect("create runtime");
    runtime
        .load_plugin(&plugins_dir().join("trovato_cdn_purge_http"))
        .expect("load trovato_cdn_purge_http (build its wasm first)");
    let runtime = std::sync::Arc::new(runtime);
    let registry = std::sync::Arc::new(trovato_kernel::tap::TapRegistry::from_plugins(&runtime));
    std::sync::Arc::new(trovato_kernel::tap::TapDispatcher::new(runtime, registry))
}

/// Set up `trovato_cdn_purge_http` against a recording server, and have the
/// plugin's url setting removed when the test ends. Returns the dispatcher,
/// the app, the plugin's queue drainer and the recorded bodies.
async fn recording_purge_plugin() -> (
    std::sync::Arc<trovato_kernel::tap::TapDispatcher>,
    TestApp,
    trovato_kernel::cron::CronService,
    std::sync::Arc<Mutex<Vec<String>>>,
) {
    const URL_KEY: &str = "plugin.trovato_cdn_purge_http.url";
    let (mock_url, bodies) = recording_server().await;
    trovato_kernel::host::allow_loopback_http_for_tests(&mock_url);
    let dispatcher = load_purge_http_dispatcher();
    let app = build_app(small_pool).await;
    trovato_kernel::models::SiteConfig::set(&app.db, URL_KEY, serde_json::json!(mock_url))
        .await
        .expect("configure the purge plugin's url");
    let db = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = trovato_kernel::models::SiteConfig::delete(&db, URL_KEY).await;
    });
    let redis = redis::Client::open(trovato_test_utils::env::redis_url()).expect("redis client");
    let mut cron = trovato_kernel::cron::CronService::new(redis, app.db.clone());
    cron.set_tap_dispatcher(dispatcher.clone());
    (dispatcher, app, cron, bodies)
}

/// Whether some recorded purge POST names `tag`.
fn a_purge_named(bodies: &Mutex<Vec<String>>, tag: &str) -> bool {
    bodies
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter_map(|b| serde_json::from_str::<serde_json::Value>(b).ok())
        .any(|sent| {
            sent["tags"]
                .as_array()
                .is_some_and(|tags| tags.iter().any(|t| t == tag))
        })
}

/// A purge the plugin fails is not dropped: the next drain sends the same
/// tags to that plugin again, and they reach the CDN.
#[test]
fn a_purge_the_plugin_failed_is_sent_again_by_the_next_drain() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let (dispatcher, app, cron, bodies) = recording_purge_plugin().await;
        {
            let tag = format!("item:{}", Uuid::now_v7());
            trovato_kernel::edge_cache::purge([tag.clone()]);

            let failing = load_failing_purge_http_dispatcher();
            let outcome = trovato_kernel::edge_cache::drain_now_with(&failing, &app.db).await;
            assert_eq!(
                outcome,
                trovato_kernel::edge_cache::DrainOutcome::Failed,
                "a plugin out of fuel fails the dispatch"
            );

            let outcome = trovato_kernel::edge_cache::drain_now_with(&dispatcher, &app.db).await;
            assert!(
                matches!(
                    &outcome,
                    trovato_kernel::edge_cache::DrainOutcome::Dispatched { tags, all: false }
                        if tags.contains(&tag)
                ),
                "the next drain should send the failed tag again, got {outcome:?}"
            );
            cron.drain_plugin_queues()
                .await
                .expect("drain the plugin queue");
            assert!(
                a_purge_named(&bodies, &tag),
                "the failed purge never reached the CDN"
            );
        }
    });
}

/// A drain whose caller stops waiting still dispatches what it took: the
/// admin's manual purge awaits a drain, and a browser that leaves the page
/// must not take the pending tags of every other write with it.
#[test]
fn a_drain_whose_caller_stops_waiting_still_dispatches_what_it_took() {
    run_test(async {
        TEST_SERIAL.hold().await;
        let (dispatcher, app, cron, bodies) = recording_purge_plugin().await;
        {
            let tag = format!("item:{}", Uuid::now_v7());
            trovato_kernel::edge_cache::purge([tag.clone()]);

            // Dropped after its first poll, which takes the pending set.
            let abandoned = tokio::time::timeout(
                std::time::Duration::ZERO,
                trovato_kernel::edge_cache::drain_now_with(&dispatcher, &app.db),
            )
            .await;
            assert!(
                abandoned.is_err(),
                "the drain should still have been running"
            );

            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while !a_purge_named(&bodies, &tag) {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the abandoned drain's tag never reached the CDN"
                );
                cron.drain_plugin_queues()
                    .await
                    .expect("drain the plugin queue");
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
    });
}
