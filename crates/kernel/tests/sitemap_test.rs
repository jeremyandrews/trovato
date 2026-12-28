#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `/sitemap.xml` and `/robots.txt`, served by the real router.
//!
//! The unit tests in `routes::sitemap` cover the rendering of one entry. What is
//! pinned here is what the route actually serves, the defect being that every
//! `<loc>` carried a bare path — `/blog/hello` rather than
//! `https://example.com/blog/hello`. The sitemap protocol requires a full URL,
//! and a sitemap is fetched with no request context to resolve a relative path
//! against, so every address in it was unusable.
//!
//! The second half is translations: a translated item is a page at more than one
//! address, and before this each item appeared once, in the default language,
//! with no `hreflang` alternates at all.
//!
//! Each item test serves its sitemap on a site of its own (`common::own_site`),
//! on that site's host. The index of a site is built from a list of where its
//! chunks start, cached for the site; a site with nothing to list keeps its
//! empty list for a minute. On the default site, which every test shares, a
//! request made before this test's item existed (`sitemap_chunks_test`'s route
//! test, on a fresh database) left that empty list behind, and the item was
//! missing from the index until it expired (B575bq). A site of the test's own
//! has no list until the test asks for one, after its item exists.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::own_site::{OwnSite, host_app, own_site};
use common::{TestApp, defer_cleanup, hold_until_cleanup, run_test, shared_app};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, CreateUrlAlias, SiteConfig, UrlAlias};
use trovato_kernel::routes::sitemap::AI_CRAWLERS;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// `robots.txt` reads several `site_config` keys, shared with every other
/// test that touches them; one at a time.
static ROBOTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Set a `site_config` key for the length of the test, restoring what was
/// there, like `listing_settings_test.rs`'s `set_site`.
async fn set_site(app: &TestApp, key: &'static str, value: serde_json::Value) {
    let before = SiteConfig::get(&app.db, key).await.unwrap();
    SiteConfig::set(&app.db, key, value).await.unwrap();
    let state = app.state.clone();
    defer_cleanup(move || async move {
        match before {
            Some(v) => {
                let _ = SiteConfig::set(state.db(), key, v).await;
            }
            None => {
                let _ = SiteConfig::delete(state.db(), key).await;
            }
        }
    });
}

/// Advisory-lock key guarding this file's item-type seeding.
const TYPE_SEED_LOCK: i64 = 0x_F403_0000_0002;

/// This file's own item type, so its items cannot be confused with another
/// file's in a sitemap that necessarily lists the whole site.
const ITEM_TYPE: &str = "sitemap_test";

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
         VALUES ($1, 'Sitemap Test', 'Fixture type for sitemap tests', true, 'Title', 'core', $2) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(ITEM_TYPE)
    .bind(&settings)
    .execute(&mut *tx)
    .await
    .expect("seed sitemap test item type");

    tx.commit().await.expect("commit type seed");

    app.state
        .content_types()
        .replace(
            ITEM_TYPE,
            "Sitemap Test",
            Some("Fixture type for sitemap tests"),
            settings,
        )
        .await
        .ok();
}

/// A published item on `site`, with a URL alias unique to this run. The site's
/// removal takes both with it.
async fn create_aliased_item(site: &OwnSite, slug: &str) -> (Uuid, String) {
    let app = host_app();
    ensure_item_type(app).await;
    let alias = format!("/{slug}");
    let id = site
        .within(async {
            let id = app
                .state
                .items()
                .create(
                    CreateItem {
                        item_type: ITEM_TYPE.to_string(),
                        title: "Sitemap fixture".to_string(),
                        author_id: Uuid::nil(),
                        status: Some(1),
                        promote: Some(0),
                        sticky: Some(0),
                        fields: Some(serde_json::json!({})),
                        stage_id: Some(LIVE_STAGE_ID),
                        language: Some("en".to_string()),
                        log: Some("sitemap test".to_string()),
                    },
                    &admin(),
                )
                .await
                .expect("create item")
                .id;
            UrlAlias::create(
                &app.db,
                CreateUrlAlias {
                    source: format!("/item/{id}"),
                    alias: alias.clone(),
                    language: Some("en".to_string()),
                    stage_id: Some(LIVE_STAGE_ID),
                },
            )
            .await
            .expect("create alias");
            id
        })
        .await;
    (id, alias)
}

async fn translate(item: Uuid, language: &'static str) {
    let app = host_app();
    // `item_translation` is the translation plugin's table, which the shared
    // app does not create. Without this the file passed only when an earlier
    // target in the same database had migrated the plugin, which is shard
    // order, not a fixture.
    common::ensure_translation_table(app);
    sqlx::query(
        "INSERT INTO item_translation (item_id, language, title, fields) \
         VALUES ($1, $2, 'Tradotto', '{}'::jsonb) \
         ON CONFLICT (item_id, language) DO NOTHING",
    )
    .bind(item)
    .bind(language)
    .execute(&app.db)
    .await
    .expect("record translation");
    // The table has no key to the item, so the item's removal leaves the row.
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item_translation WHERE item_id = $1 AND language = $2")
            .bind(item)
            .bind(language)
            .execute(&db)
            .await;
    });
}

/// The body of `request`, which must be answered `200 OK`.
async fn fetch_request(app: &TestApp, request: Request<Body>) -> String {
    let path = request.uri().to_string();
    let response = app.request(request).await;
    assert_eq!(response.status(), StatusCode::OK, "{path} must be served");
    let body = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8(body.to_vec()).expect("utf-8 body")
}

/// `path` on the default site of the shared app.
async fn fetch(app: &TestApp, path: &str) -> String {
    fetch_request(
        app,
        Request::builder()
            .uri(path)
            .body(Body::empty())
            .expect("build request"),
    )
    .await
}

/// Every item chunk of `site`'s sitemap, joined: `/sitemap.xml` is an index of
/// them. Requested on the site's host, as a crawler would.
async fn fetch_sitemap(site: &OwnSite) -> String {
    let app = host_app();
    let index = fetch_request(app, site.get("/sitemap.xml")).await;
    let mut all = String::new();
    for path in common::sitemap_chunk_paths(&index) {
        all.push_str(&fetch_request(app, site.get(&path)).await);
    }
    all
}

/// The address every absolute link of `site` starts with: its own host, under
/// the network's `https` scheme, written out here rather than asked of the
/// code under test.
fn base_of(site: &OwnSite) -> String {
    format!("https://{}", site.host)
}

/// The defect, at the layer it lives: the served document's `<loc>` values were
/// paths, which the sitemap protocol does not accept.
#[test]
fn every_loc_the_route_serves_is_absolute() {
    run_test(async {
        let site = own_site("b575bq-absolute").await;
        let slug = format!("sitemap-absolute-{}", Uuid::now_v7().simple());
        let (_id, alias) = create_aliased_item(&site, &slug).await;

        let xml = fetch_sitemap(&site).await;
        let base = base_of(&site);

        assert!(
            xml.contains(&format!("<loc>{base}{alias}</loc>")),
            "the item's absolute address is missing from the sitemap"
        );
        assert!(
            !xml.contains(&format!("<loc>{alias}</loc>")),
            "a relative <loc> is the defect this fixes"
        );
        // Not one entry anywhere in the document may be relative.
        for line in xml.lines().filter(|l| l.contains("<loc>")) {
            let loc = line
                .trim()
                .trim_start_matches("<loc>")
                .trim_end_matches("</loc>");
            assert!(
                loc.starts_with("http://") || loc.starts_with("https://"),
                "relative <loc> served: {loc}"
            );
        }
    });
}

/// A translated item is a page at more than one address. Each one is listed, and
/// each carries the whole alternate set including `x-default`.
#[test]
fn a_translated_item_is_listed_at_every_address_with_alternates() {
    run_test(async {
        let site = own_site("b575bq-translated").await;
        let slug = format!("sitemap-translated-{}", Uuid::now_v7().simple());
        let (id, alias) = create_aliased_item(&site, &slug).await;
        translate(id, "it").await;

        let xml = fetch_sitemap(&site).await;
        let base = base_of(&site);

        assert!(
            xml.contains(&format!("<loc>{base}{alias}</loc>")),
            "the default-language address is missing"
        );
        assert!(
            xml.contains(&format!("<loc>{base}/it{alias}</loc>")),
            "the Italian address is missing: a translated page was listed once"
        );
        assert!(
            xml.contains(&format!(
                "<xhtml:link rel=\"alternate\" hreflang=\"it\" href=\"{base}/it{alias}\"/>"
            )),
            "no Italian hreflang alternate"
        );
        assert!(
            xml.contains(&format!(
                "<xhtml:link rel=\"alternate\" hreflang=\"x-default\" href=\"{base}{alias}\"/>"
            )),
            "no x-default alternate"
        );
        assert!(
            xml.contains("xmlns:xhtml=\"http://www.w3.org/1999/xhtml\""),
            "xhtml:link needs its namespace declared or the document is invalid"
        );
    });
}

/// An untranslated item is still listed once, with no alternates: a lone
/// `xhtml:link` pointing at the entry's own address says nothing.
#[test]
fn an_untranslated_item_gets_one_entry() {
    run_test(async {
        let site = own_site("b575bq-single").await;
        let slug = format!("sitemap-single-{}", Uuid::now_v7().simple());
        let (_id, alias) = create_aliased_item(&site, &slug).await;

        let xml = fetch_sitemap(&site).await;
        let base = base_of(&site);

        let entries = xml.matches(&format!("<loc>{base}{alias}</loc>")).count();
        assert_eq!(entries, 1, "an untranslated item is listed once");
        assert!(
            !xml.contains(&format!("href=\"{base}/it{alias}\"")),
            "no alternate for a language the item does not exist in"
        );
    });
}

/// `robots.txt` names the sitemap by a full URL, which the specification
/// requires for the same reason.
#[test]
fn robots_txt_points_at_an_absolute_sitemap() {
    run_test(async {
        let app = shared_app().await;
        let body = fetch(app, "/robots.txt").await;
        let base = app.state.runtime().site_url.trim_end_matches('/');

        assert!(
            body.contains(&format!("Sitemap: {base}/sitemap.xml")),
            "got {body}"
        );
        assert!(
            !body.contains("Sitemap: /sitemap.xml"),
            "a relative sitemap reference is what this fixes"
        );
    });
}

/// B358: the admin-settable crawler toggles and custom text change what
/// `/robots.txt` serves, byte for byte, with no other change to the format.
#[test]
fn robots_txt_reflects_the_stored_crawler_toggles_and_custom_text() {
    run_test(async {
        hold_until_cleanup(ROBOTS.lock().await);
        let app = shared_app().await;
        common::hold_across_processes(&app.db, "site_config:robots_and_crawlers").await;
        for (_, key) in AI_CRAWLERS {
            set_site(app, key, serde_json::json!(false)).await;
        }
        set_site(app, "robots_txt_custom", serde_json::json!("")).await;

        let base = app.state.runtime().site_url.trim_end_matches('/');
        let plain = fetch(app, "/robots.txt").await;
        assert_eq!(
            plain,
            format!("User-agent: *\nAllow: /\n\nSitemap: {base}/sitemap.xml"),
            "with nothing blocked and no custom text, the body is just the \
             default rule and the sitemap reference"
        );

        set_site(app, "gptbot_blocked", serde_json::json!(true)).await;
        set_site(app, "ccbot_blocked", serde_json::json!(true)).await;
        set_site(
            app,
            "robots_txt_custom",
            serde_json::json!("User-agent: Nosy\nDisallow: /private"),
        )
        .await;

        let body = fetch(app, "/robots.txt").await;
        assert_eq!(
            body,
            format!(
                "# AI Search Engine Crawlers (managed by Trovato SEO)\n\
                 User-agent: GPTBot\nDisallow: /\n\n\
                 User-agent: CCBot\nDisallow: /\n\n\n\
                 # End AI Search Engine Crawlers\n\n\
                 User-agent: *\nAllow: /\n\n\
                 User-agent: Nosy\nDisallow: /private\n\n\
                 Sitemap: {base}/sitemap.xml"
            ),
            "got {body}"
        );
        // An unblocked crawler never named.
        assert!(!body.contains("ClaudeBot"));
        assert!(!body.contains("PerplexityBot"));
    });
}

/// The nine `site_config` reads `robots_txt` used to make one at a time are
/// now one query: with an administrator's session, `Server-Timing` carries
/// the real count.
#[test]
fn robots_txt_reads_its_settings_in_one_query() {
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    run_test(async {
        hold_until_cleanup(ROBOTS.lock().await);
        let app = shared_app().await;
        common::hold_across_processes(&app.db, "site_config:robots_and_crawlers").await;
        for (_, key) in AI_CRAWLERS {
            set_site(app, key, serde_json::json!(true)).await;
        }
        set_site(
            app,
            "robots_txt_custom",
            serde_json::json!("User-agent: Nosy\nDisallow: /private"),
        )
        .await;

        common::scoped_subscribers_see_every_callsite();
        let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::registry().with(Statements(seen.clone()));
        let response = app
            .request(Request::get("/robots.txt").body(Body::empty()).unwrap())
            .with_subscriber(subscriber)
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let statements = seen.lock().unwrap().clone();
        // Other per-request middleware (maintenance mode, among others) reads
        // its own single `site_config` key on every route; what this proves
        // is that `robots_txt` itself reads its nine in the one batched
        // statement, not nine single-key ones.
        let batched_reads: Vec<&String> = statements
            .iter()
            .filter(|sql| sql.contains("site_config") && sql.contains("ANY("))
            .collect();
        assert_eq!(
            batched_reads.len(),
            1,
            "robots_txt must read its nine settings in one batched query: {statements:#?}"
        );
        assert!(
            batched_reads[0].contains(" 9 9 "),
            "the one batched query must return all nine stored keys: {}",
            batched_reads[0]
        );

        // No single-key read besides the batch: `robots_txt` adds exactly the one
        // batched statement to what every request already runs, so a page that
        // reads none of its own (an unknown path) runs as many `site_config`
        // statements as `/robots.txt` does, less that one.
        let site_config_statements = |sqls: &[String]| {
            sqls.iter()
                .filter(|sql| sql.contains("site_config"))
                .count()
        };
        let baseline_seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let subscriber = tracing_subscriber::registry().with(Statements(baseline_seen.clone()));
        let _ = app
            .request(
                Request::get("/no-such-page-b358-robots-baseline")
                    .body(Body::empty())
                    .unwrap(),
            )
            .with_subscriber(subscriber)
            .await;
        let baseline = site_config_statements(&baseline_seen.lock().unwrap());
        assert!(
            site_config_statements(&statements) <= baseline + 1,
            "robots_txt ran more than its one batched site_config statement beyond the \
             {baseline} every request runs: {statements:#?}"
        );
    });
}

/// Records every statement sqlx runs, from its `sqlx::query` events (as
/// `alias_resolution_test.rs`'s `an_aliased_page_runs_one_alias_query` does).
struct Statements(std::sync::Arc<std::sync::Mutex<Vec<String>>>);

struct StatementText(String);

impl tracing::field::Visit for StatementText {
    fn record_debug(&mut self, _field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0.push_str(&format!("{value:?} "));
    }

    fn record_str(&mut self, _field: &tracing::field::Field, value: &str) {
        self.0.push_str(value);
        self.0.push(' ');
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Statements {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if event.metadata().target() == "sqlx::query" {
            let mut text = StatementText(String::new());
            event.record(&mut text);
            self.0.lock().unwrap().push(text.0);
        }
    }
}
