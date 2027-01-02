#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every site has its own search weights and lenses (hosted tenancy part S11,
//! `docs/design/hosted-tenancy.md`, "What S11 built").
//!
//! A site owns the search weights of one type as a set, and one lens: once it
//! has set either, only its own counts, and until then it reads what the kernel
//! or a plugin ships. What one site changes, the main site included, no other
//! sees: not in its search, not in its pages, not in its queue or its caches.
//!
//! The tests of running sites share one `host` mode app on a scratch database
//! of this file's own, because they change the main site too. What an upgrade
//! does is in `site_search_and_lenses_upgrade_test.rs`. Requires Postgres and
//! Redis.

mod common;

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, extract_cookies, form_fields, run_test};
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::cache::generation::{CacheKind, bump_tenant};
use trovato_kernel::cache::page;
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml as config_yaml;
use trovato_kernel::display::store;
use trovato_kernel::group::{GroupContentType, GroupType, GroupVisibility};
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::middleware::edge_cache::DEFAULT_TAG_HEADER;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItem, ItemType, User};
use trovato_kernel::services::{site_templates, tenant_service};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg57s11-test.invalid";
const BASE_DOMAIN: &str = "bg57s11-test.invalid";
const PASSWORD: &str = "test-password-123";
const PAGE_CACHE: &str = "x-trovato-page-cache";

// ---------------------------------------------------------------------------
// The app, its sites and their types
// ---------------------------------------------------------------------------

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let db = common::migrated_db::migrated_scratch_db("bg57s11_app").await;
                let url = db.url();
                db.drop_at_exit();
                TestApp::for_site(move |config| {
                    config.database_url = url;
                    config.database_max_connections = 10;
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                    config.runtime.page_cache.ttl_secs = 300;
                    config.runtime.edge_cache.max_age = 60;
                    config.runtime.edge_cache.s_maxage = 600;
                    config.site_url = format!("https://{NETWORK_HOST}");
                })
                .await
            })
        })
        .join()
        .expect("host mode test app init thread panicked")
    })
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

/// A type name no other test uses.
fn type_name(what: &str) -> String {
    format!("{what}_{}", suffix())
}

fn scope_of(tenant: Uuid) -> Scope {
    Scope {
        tenant,
        network_host: tenant == DEFAULT_TENANT_ID,
    }
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

struct Site {
    host: String,
    tenant: Uuid,
    machine: String,
    owner: Uuid,
}

/// The main site, as [`Site`].
fn main_site() -> Site {
    Site {
        host: NETWORK_HOST.to_string(),
        tenant: DEFAULT_TENANT_ID,
        machine: "default".to_string(),
        owner: Uuid::nil(),
    }
}

/// A site made through the production service, owned by its own `owner`.
async fn seed_site(label: &str) -> Site {
    let app = app();
    let machine = format!("{label}-{}", suffix());
    let created = tenant_service::create_site_with_new_owner(
        &app.db,
        label,
        &machine,
        "owner",
        &format!("owner-{machine}@{BASE_DOMAIN}"),
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create site");
    let host = created.primary_domain.expect("a primary domain");
    // This server hears of it now and not at its next poll.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(&host).map(|t| t.id) != Some(created.tenant.id) {
        assert!(std::time::Instant::now() < deadline, "{host} never routed");
        app.state
            .tenant_domains()
            .reload_from_db(&app.db)
            .await
            .expect("load the sites' addresses");
    }
    Site {
        host,
        tenant: created.tenant.id,
        machine,
        owner: created.owner_id,
    }
}

fn text_field(name: &str) -> Value {
    json!({
        "field_name": name, "field_type": { "Text": { "max_length": null } },
        "label": name, "required": false, "cardinality": 1, "settings": {},
        "personal_data": false,
    })
}

/// The fields every type here has.
const FIELDS: [&str; 2] = ["first", "second"];

fn settings() -> Value {
    json!({ "fields": FIELDS.map(text_field) })
}

fn definitions() -> Vec<trovato_sdk::types::FieldDefinition> {
    serde_json::from_value(settings()["fields"].clone()).unwrap()
}

/// A content type as a plugin's migration seeds one: every site reads it.
async fn shipped(pool: &PgPool, name: &str) {
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings, kind) \
         VALUES ($1, $1, 'As shipped', true, 'Title', 'trovato_probe', $2, 'content') \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(name)
    .bind(settings())
    .execute(pool)
    .await
    .expect("seed a shipped type");
}

/// [`shipped`] on the shared app, known to it.
async fn shipped_type(what: &str) -> String {
    let name = type_name(what);
    shipped(&app().db, &name).await;
    app().state.content_types().reload_from_db().await.unwrap();
    name
}

/// A lens as a plugin's migration ships one.
async fn ship_lens(pool: &PgPool, kind: &str, lens: &str, config: Value) {
    sqlx::query(
        "INSERT INTO lens_config (item_type, lens, config, changed) VALUES ($1, $2, $3, 1) \
         ON CONFLICT (item_type, lens) DO UPDATE SET config = EXCLUDED.config, \
         changed = lens_config.changed + 1",
    )
    .bind(kind)
    .bind(lens)
    .bind(config)
    .execute(pool)
    .await
    .expect("ship a lens");
}

/// A search weight as a plugin's migration ships one.
async fn ship_weight(pool: &PgPool, kind: &str, field: &str, weight: &str) {
    sqlx::query(
        "INSERT INTO search_field_config (id, bundle, field_name, weight) VALUES ($1, $2, $3, $4)",
    )
    .bind(Uuid::now_v7())
    .bind(kind)
    .bind(field)
    .bind(weight)
    .execute(pool)
    .await
    .expect("ship a weight");
}

/// The configuration of a lens that draws the title and `field`, and no other.
fn only(field: &str) -> Value {
    json!({ "fields": [{ "field": "title" }, { "field": field, "label": "hidden" }] })
}

/// `site` saves `lens` of `kind`, drawing `field` alone.
async fn set_lens(site: &Site, kind: &str, lens: &str, field: &str) {
    let config = serde_json::from_value(only(field)).unwrap();
    tenant_scope::scope(
        scope_of(site.tenant),
        store::save(&app().db, kind, lens, &config, &definitions()),
    )
    .await
    .expect("save the lens")
    .expect("a valid lens");
}

/// `site` gives `field` of `kind` the search weight `weight`.
async fn set_weight(site: &Site, kind: &str, field: &str, weight: char) {
    tenant_scope::scope(
        scope_of(site.tenant),
        app().state.search().configure_field(kind, field, weight),
    )
    .await
    .expect("weight a field");
}

/// The weights `site` reads for `kind`.
async fn weights(site: &Site, kind: &str) -> BTreeMap<String, char> {
    tenant_scope::scope(
        scope_of(site.tenant),
        app().state.search().list_field_configs(kind),
    )
    .await
    .expect("list the weights")
    .into_iter()
    .map(|c| (c.field_name, c.weight))
    .collect()
}

fn is(pairs: &[(&str, char)]) -> BTreeMap<String, char> {
    pairs
        .iter()
        .map(|(field, weight)| ((*field).to_string(), *weight))
        .collect()
}

/// What cron does after a change: the vectors it queued, then the pages it
/// purged. A purge another test queued goes too, which clears no page of this
/// test's sites, and a job another test's drain took is waited for.
async fn settle() {
    for _ in 0..1000 {
        app()
            .state
            .cron()
            .drain_search_vectors()
            .await
            .expect("build the vectors again");
        let left: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM plugin_queue WHERE plugin_name = $1 AND queue_name = $2",
        )
        .bind(trovato_kernel::services::catalogue_split::VECTORS_PLUGIN)
        .bind(trovato_kernel::services::catalogue_split::VECTORS_QUEUE)
        .fetch_one(&app().db)
        .await
        .expect("count the vector jobs");
        if left == 0 {
            trovato_kernel::edge_cache::drain_now(&app().state).await;
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("the vector jobs were never done");
}

async fn make_item(site: &Site, kind: &str, title: &str, first: &str, second: &str) -> Uuid {
    let input = CreateItem {
        item_type: kind.to_string(),
        title: title.to_string(),
        author_id: site.owner,
        status: Some(1),
        promote: None,
        sticky: None,
        fields: Some(json!({ "first": { "value": first }, "second": { "value": second } })),
        stage_id: Some(LIVE_STAGE_ID),
        language: Some("en".to_string()),
        log: None,
    };
    tenant_scope::scope(
        scope_of(site.tenant),
        app().state.items().create(input, &admin()),
    )
    .await
    .expect("create an item")
    .id
}

/// Two items on `site`, `word` in the first field of one and in the second of
/// the other, titled after the field that holds it.
async fn two_items(site: &Site, kind: &str, word: &str) {
    make_item(site, kind, "In the first", word, "nothing").await;
    make_item(site, kind, "In the second", "nothing", word).await;
}

/// A page of `site` as a visitor sees it, drawn for this visit.
async fn visit(site: &Site, path: &str) -> String {
    let join = if path.contains('?') { '&' } else { '?' };
    visit_cached(site, &format!("{path}{join}visit={}", suffix()))
        .await
        .0
}

/// A page of `site` as a visitor sees it, and what the page cache did.
async fn visit_cached(site: &Site, path: &str) -> (String, Option<String>) {
    let (body, cache, _) = visit_tagged(site, path).await;
    (body, cache)
}

/// [`visit_cached`], and the tags a purge of the page would name.
async fn visit_tagged(site: &Site, path: &str) -> (String, Option<String>, Vec<String>) {
    let response = app()
        .request(
            Request::get(path)
                .header(header::HOST, &site.host)
                .header("accept", "text/html")
                .header("x-forwarded-for", common::test_ip_for(&suffix()))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let status = response.status();
    let cache = response
        .headers()
        .get(PAGE_CACHE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    let tags = response
        .headers()
        .get(DEFAULT_TAG_HEADER)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .split([' ', ','])
        .filter(|tag| !tag.is_empty())
        .map(str::to_string)
        .collect();
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    let body = String::from_utf8_lossy(&bytes).into_owned();
    assert_eq!(status, StatusCode::OK, "{} {path}: {body}", site.host);
    (body, cache, tags)
}

/// The titles a visitor of `site` finds by `word`, best first.
async fn found(site: &Site, word: &str) -> Vec<String> {
    let body = visit(site, &format!("/api/v1/search?q={word}")).await;
    let answer: Value = serde_json::from_str(&body).unwrap();
    let rows = answer
        .get("items")
        .or_else(|| answer.get("data"))
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("no list in {answer}"));
    rows.iter()
        .map(|r| r["title"].as_str().unwrap().to_string())
        .collect()
}

const FIRST: [&str; 2] = ["In the first", "In the second"];
const SECOND: [&str; 2] = ["In the second", "In the first"];

/// A listing of `kind` for `site` alone, drawn with `summary`, whose feed is at
/// the returned path beside the page's.
async fn listing(site: &Site, kind: &str) -> (String, String) {
    let id = format!("s11_list_{}", suffix());
    let feed = format!("/{id}.xml");
    let query = serde_json::from_value(json!({
        "query_id": id,
        "label": "Everything",
        "description": null,
        "definition": {
            "base_table": "item",
            "item_type": kind,
            "sorts": [{ "field": "created", "direction": "desc" }],
        },
        "display": {
            "format": "list",
            "items_per_page": 10,
            "row": { "lens": "summary" },
            "feed": { "path": feed, "title": "Everything", "items": 10, "full_content": true },
        },
        "plugin": "core",
    }))
    .expect("a listing");
    tenant_scope::scope(
        scope_of(site.tenant),
        app().state.gather().register_query(query),
    )
    .await
    .expect("save the listing");
    (format!("/gather/{id}"), feed)
}

async fn count(sql: &'static str, tenant: Uuid, kind: &str) -> i64 {
    sqlx::query_scalar(sql)
        .bind(tenant)
        .bind(kind)
        .fetch_one(&app().db)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
}

const OWN_WEIGHTS: &str =
    "SELECT COUNT(*) FROM site_search_field_config WHERE tenant_id = $1 AND item_type = $2";
const OWN_LENSES: &str =
    "SELECT COUNT(*) FROM site_lens_config WHERE tenant_id = $1 AND item_type = $2";

// ---------------------------------------------------------------------------
// Somebody at a browser
// ---------------------------------------------------------------------------

struct Browser {
    host: String,
    ip: String,
    cookies: String,
}

impl Browser {
    /// The owner of `site` signed in, with a password set now: making one takes time, and
    /// most sites here have nobody sign in.
    async fn owner_of(site: &Site) -> Self {
        User::update_password(&app().db, site.owner, PASSWORD)
            .await
            .expect("set the owner's password");
        let mut browser = Self {
            host: site.host.clone(),
            ip: common::test_ip_for(&Uuid::now_v7().to_string()),
            cookies: String::new(),
        };
        let response = app()
            .request(
                Request::post("/user/login/json")
                    .header(header::HOST, &browser.host)
                    .header("content-type", "application/json")
                    .header("x-forwarded-for", &browser.ip)
                    .body(Body::from(
                        json!({ "username": "owner", "password": PASSWORD }).to_string(),
                    ))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK, "sign the owner in");
        browser.cookies = extract_cookies(&response);
        browser
    }

    async fn send(
        &self,
        request: axum::http::request::Builder,
        body: String,
    ) -> (StatusCode, String) {
        let response = app()
            .request_with_cookies(
                request
                    .header(header::HOST, &self.host)
                    .header("x-forwarded-for", &self.ip)
                    .header("accept", "text/html")
                    .body(Body::from(body))
                    .unwrap(),
                &self.cookies,
            )
            .await;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn page(&self, path: &str) -> String {
        let (status, body) = self.send(Request::get(path), String::new()).await;
        assert_eq!(status, StatusCode::OK, "{} {path}: {body}", self.host);
        body
    }

    /// Open `path` and post its form `form` to `action` with `fields`.
    async fn submit(&self, path: &str, form: &str, action: &str, fields: &str) {
        let mut body = form_fields(&self.page(path).await, form);
        body.push('&');
        body.push_str(fields);
        let (status, answer) = self
            .send(
                Request::post(action).header("content-type", "application/x-www-form-urlencoded"),
                body,
            )
            .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{action}: {answer}");
    }
}

// ---------------------------------------------------------------------------
// Search weights
// ---------------------------------------------------------------------------

/// Two sites and the main site weight one type their own way and their searches
/// put the same items in another order; a site that set nothing keeps what is
/// shipped, whatever the others do.
#[test]
fn each_site_orders_its_search_by_its_own_weights() {
    run_test(async {
        let (a, b, untouched) = (
            seed_site("s11a").await,
            seed_site("s11b").await,
            seed_site("s11c").await,
        );
        let network = main_site();
        let kind = shipped_type("leaflet").await;
        ship_weight(&app().db, &kind, "second", "C").await;
        let word = format!("plum{}", suffix());
        let sites = [&a, &b, &untouched, &network];
        for site in sites {
            two_items(site, &kind, &word).await;
        }
        for site in sites {
            assert_eq!(found(site, &word).await, SECOND, "{} as shipped", site.host);
        }

        set_weight(&a, &kind, "first", 'B').await;
        settle().await;
        assert_eq!(found(&a, &word).await, FIRST);
        for site in [&b, &untouched, &network] {
            assert_eq!(found(site, &word).await, SECOND, "{} changed", site.host);
        }
        // Setting one weight keeps the others the site read.
        assert_eq!(
            weights(&a, &kind).await,
            is(&[("first", 'B'), ("second", 'C')])
        );

        // The main site's change is the main site's.
        set_weight(&network, &kind, "first", 'B').await;
        settle().await;
        assert_eq!(found(&network, &word).await, FIRST);
        for site in [&b, &untouched] {
            assert_eq!(found(site, &word).await, SECOND, "{} changed", site.host);
            assert_eq!(weights(site, &kind).await, is(&[("second", 'C')]));
        }

        // An item saved later follows its own site's too.
        set_weight(&b, &kind, "second", 'B').await;
        let later = format!("quince{}", suffix());
        for site in sites {
            two_items(site, &kind, &later).await;
        }
        assert_eq!(found(&a, &later).await, FIRST);
        assert_eq!(found(&b, &later).await, SECOND);
        assert_eq!(found(&untouched, &later).await, SECOND);
    });
}

/// A site takes a shipped weight away and it stays away, also when it was the
/// last: a site may weight nothing. No other site loses it.
#[test]
fn a_shipped_weight_a_site_removes_stays_removed() {
    run_test(async {
        let (a, b) = (seed_site("s11ra").await, seed_site("s11rb").await);
        let kind = shipped_type("folder").await;
        ship_weight(&app().db, &kind, "second", "B").await;
        let word = format!("damson{}", suffix());
        for site in [&a, &b] {
            two_items(site, &kind, &word).await;
        }
        let removed = tenant_scope::scope(
            scope_of(a.tenant),
            app().state.search().remove_field_config(&kind, "second"),
        )
        .await
        .expect("remove a shipped weight");
        assert!(removed);
        settle().await;
        assert_eq!(weights(&a, &kind).await, BTreeMap::new());
        assert_eq!(weights(&b, &kind).await, is(&[("second", 'B')]));
        assert_eq!(found(&b, &word).await, SECOND);
        let ranks: BTreeSet<String> = sqlx::query_scalar(
            "SELECT ts_rank(search_vector, plainto_tsquery('english', $3))::text FROM item \
             WHERE tenant_id = $1 AND type = $2",
        )
        .bind(a.tenant)
        .bind(&kind)
        .bind(&word)
        .fetch_all(&app().db)
        .await
        .unwrap()
        .into_iter()
        .collect();
        assert_eq!(ranks.len(), 1, "one field still outranks the other");
        // Nor does it come back when the kinds are read again.
        app().state.content_types().reload_from_db().await.unwrap();
        assert_eq!(weights(&a, &kind).await, BTreeMap::new());
    });
}

/// A site's owner weights a type only that site has, takes the weight away and
/// goes back to the shared ones on the screens they have today, which no other
/// site's owner sees anything of.
#[test]
fn an_owner_weights_the_sites_own_types_on_the_screens() {
    run_test(async {
        let (a, b) = (seed_site("s11oa").await, seed_site("s11ob").await);
        let kind = type_name("diary");
        tenant_scope::scope(
            scope_of(a.tenant),
            app()
                .state
                .content_types()
                .create(&kind, "Diary", None, settings()),
        )
        .await
        .expect("a type of the site's own");
        let word = format!("medlar{}", suffix());
        two_items(&a, &kind, &word).await;

        let owner = Browser::owner_of(&a).await;
        let page = format!("/admin/structure/types/{kind}/search");
        owner
            .submit(
                &page,
                "search_weight_form",
                &format!("{page}/add"),
                "field_name=second&weight=B",
            )
            .await;
        settle().await;
        assert_eq!(weights(&a, &kind).await, is(&[("second", 'B')]));
        assert_eq!(found(&a, &word).await, SECOND);

        // A shipped type of both: B's owner changes nothing of A's.
        let kind = shipped_type("poster").await;
        ship_weight(&app().db, &kind, "first", "C").await;
        let page = format!("/admin/structure/types/{kind}/search");
        let shown = owner.page(&page).await;
        assert!(!shown.contains("search/restore"), "nothing to go back from");
        let delete = format!("{page}/first/delete");
        owner
            .submit(&delete, "search_weight_delete_form", &delete, "")
            .await;
        assert_eq!(weights(&a, &kind).await, BTreeMap::new());
        assert_eq!(weights(&b, &kind).await, is(&[("first", 'C')]));
        let other = Browser::owner_of(&b).await;
        assert!(other.page(&page).await.contains("weight--C"));

        // And back to the shared ones, after a question.
        assert!(owner.page(&page).await.contains("search/restore"));
        let restore = format!("{page}/restore");
        owner
            .submit(&restore, "search_weights_restore_form", &restore, "")
            .await;
        assert_eq!(weights(&a, &kind).await, is(&[("first", 'C')]));
        assert_eq!(count(OWN_WEIGHTS, a.tenant, &kind).await, 0);
    });
}

// ---------------------------------------------------------------------------
// Lenses
// ---------------------------------------------------------------------------

/// Two sites and the main site draw one type through one lens name each its
/// own way, wherever a lens draws: the page, a listing, a feed and the search
/// results. A site without its own draws what is shipped.
#[test]
fn each_site_draws_a_type_through_its_own_lenses() {
    run_test(async {
        let (a, b, untouched) = (
            seed_site("s11la").await,
            seed_site("s11lb").await,
            seed_site("s11lc").await,
        );
        let network = main_site();
        let kind = shipped_type("card").await;
        let lenses = ["full", "summary", "feed", "search_result"];
        for lens in lenses {
            ship_lens(&app().db, &kind, lens, only("first")).await;
        }
        store::reload(&app().db).await.unwrap();
        for lens in lenses {
            set_lens(&a, &kind, lens, "second").await;
            set_lens(&b, &kind, lens, "first").await;
            set_lens(&network, &kind, lens, "second").await;
        }
        for (site, drawn, left_out) in [
            (&a, "vermilion", "ultramarine"),
            (&b, "ultramarine", "vermilion"),
            (&untouched, "ultramarine", "vermilion"),
            (&network, "vermilion", "ultramarine"),
        ] {
            let word = format!("sorb{}", suffix());
            let item = make_item(site, &kind, &word, "ultramarine", "vermilion").await;
            let (list, feed) = listing(site, &kind).await;
            for path in [
                format!("/item/{item}"),
                list,
                feed,
                format!("/search?q={word}"),
            ] {
                let body = visit(site, &path).await;
                assert!(body.contains(drawn), "{} {path}: {body}", site.host);
                assert!(!body.contains(left_out), "{} {path}: {body}", site.host);
            }
        }
    });
}

/// What a plugin ships reaches each site without a lens of its own, a later
/// version too, and no site that has one.
#[test]
fn a_shipped_lens_reaches_the_sites_without_their_own() {
    run_test(async {
        let (own, none) = (seed_site("s11pa").await, seed_site("s11pb").await);
        let kind = shipped_type("sheet").await;
        ship_lens(&app().db, &kind, "full", only("first")).await;
        store::reload(&app().db).await.unwrap();
        let mut pages = Vec::new();
        for site in [&own, &none] {
            let item = make_item(site, &kind, "Untitled", "ultramarine", "vermilion").await;
            pages.push(format!("/item/{item}"));
            let body = visit(site, &pages[pages.len() - 1]).await;
            assert!(body.contains("ultramarine") && !body.contains("vermilion"));
        }
        set_lens(&own, &kind, "full", "first").await;
        // The next version of the plugin.
        ship_lens(&app().db, &kind, "full", only("second")).await;
        store::reload(&app().db).await.unwrap();
        let body = visit(&own, &pages[0]).await;
        assert!(body.contains("ultramarine") && !body.contains("vermilion"));
        let body = visit(&none, &pages[1]).await;
        assert!(body.contains("vermilion") && !body.contains("ultramarine"));

        // Deleting its own shows the shipped one again.
        tenant_scope::scope(
            scope_of(own.tenant),
            store::delete(&app().db, &kind, "full"),
        )
        .await
        .expect("delete the site's lens");
        settle().await;
        let body = visit(&own, &pages[0]).await;
        assert!(body.contains("vermilion") && !body.contains("ultramarine"));
    });
}

// ---------------------------------------------------------------------------
// What follows a change
// ---------------------------------------------------------------------------

/// The items of `kind` on `site` waiting for the static index.
async fn queued(site: &Site, kind: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM search_index_queue q JOIN item i ON i.id = q.item_id \
         WHERE i.tenant_id = $1 AND i.type = $2",
    )
    .bind(site.tenant)
    .bind(kind)
    .fetch_one(&app().db)
    .await
    .unwrap()
}

/// The search vectors of the items of `kind` on `tenant`, by id.
async fn vectors(tenant: Uuid, kind: &str) -> BTreeMap<Uuid, String> {
    sqlx::query_as::<_, (Uuid, String)>(
        "SELECT id, search_vector::text FROM item WHERE tenant_id = $1 AND type = $2",
    )
    .bind(tenant)
    .bind(kind)
    .fetch_all(&app().db)
    .await
    .unwrap()
    .into_iter()
    .collect()
}

/// How often each of `tags` was purged, by any test that uses this Redis.
async fn purges(tags: &BTreeSet<String>) -> BTreeMap<String, Option<String>> {
    let mut redis = app()
        .state
        .redis()
        .get_multiplexed_async_connection()
        .await
        .expect("connect to Redis");
    let counts: Vec<Option<String>> = redis::cmd("HMGET")
        .arg(page::TAGS_KEY)
        .arg(tags.iter().collect::<Vec<_>>())
        .query_async(&mut redis)
        .await
        .expect("read the purges");
    tags.iter().cloned().zip(counts).collect()
}

/// A change of a weight or a lens clears the cached pages of its own site that
/// show it, and a weight's builds that site's items of that type again; another
/// site's pages, queue and vectors stay as they are, whichever site it was.
#[test]
fn a_change_reaches_the_pages_and_the_index_of_its_own_site_alone() {
    run_test(async {
        let sites = [
            main_site(),
            seed_site("s11xa").await,
            seed_site("s11xb").await,
        ];
        let kind = shipped_type("notice").await;
        ship_lens(&app().db, &kind, "full", only("first")).await;
        store::reload(&app().db).await.unwrap();
        let word = format!("whitebeam{}", suffix());
        let mut paths = Vec::new();
        for site in &sites {
            let item = make_item(site, &kind, "Untitled", &word, "vermilion").await;
            // An address without a language depends on the visitor's, so no page
            // of one is shared.
            paths.push([format!("/it/item/{item}"), format!("/it/search?q={word}")]);
        }
        for changed in 0..sites.len() {
            for lens in [true, false] {
                // Another test may purge pages of the main site or of every site
                // meanwhile, which says nothing about this change: then it is made
                // again. A change that did so itself would do it each time, and end
                // at the bound. What names a site or the type of this test, no
                // other test purges.
                let mut others_purged = 0;
                for weight in ['B', 'C'].into_iter().cycle() {
                    let (seen, purged) =
                        change_and_look(&sites, &paths, &kind, changed, lens, weight).await;
                    if !purged.is_empty() {
                        others_purged += 1;
                        assert!(
                            others_purged < 50,
                            "every change of site {changed} (lens: {lens}) purges {purged:?}"
                        );
                        continue;
                    }
                    let expected: Vec<Seen> = (0..sites.len())
                        .map(|n| Seen {
                            was_cached: true,
                            still_cached: n != changed,
                            drawn_anew: n <= changed,
                            queued: !lens && n == changed,
                            indexed_again: !lens && n == changed,
                        })
                        .collect();
                    assert_eq!(seen, expected, "site {changed} changed (lens: {lens})");
                    break;
                }
            }
        }
    });
}

/// What a change did to one site.
#[derive(Debug, PartialEq)]
struct Seen {
    /// Its page that shows the thing changed was cached before.
    was_cached: bool,
    /// And after.
    still_cached: bool,
    /// Its item page draws the changed lens.
    drawn_anew: bool,
    /// Its item waits for the static index.
    queued: bool,
    /// Its item's search vector changed.
    indexed_again: bool,
}

/// The site numbered `changed` changes its lens or its weight of `kind`: what
/// that did to each of `sites`, whose item page and search page are in `paths`, and
/// the tags purged meanwhile that are on a page of another site and that another
/// test may purge.
async fn change_and_look(
    sites: &[Site],
    paths: &[[String; 2]],
    kind: &str,
    changed: usize,
    lens: bool,
    weight: char,
) -> (Vec<Seen>, Vec<String>) {
    settle().await;
    let tenants: Vec<Uuid> = sites.iter().map(|s| s.tenant).collect();
    sqlx::query(
        "DELETE FROM search_index_queue q USING item i WHERE i.id = q.item_id AND i.type = $1",
    )
    .bind(kind)
    .execute(&app().db)
    .await
    .unwrap();
    let mut before = Vec::new();
    for tenant in &tenants {
        before.push(vectors(*tenant, kind).await);
    }
    // Every page is stored, and none was purged since the counts were read. A page
    // is not stored when anything at all is purged while it is drawn.
    let mut cached = Vec::new();
    let mut counted = BTreeMap::new();
    for _ in 0..200 {
        let mut shared = BTreeSet::new();
        for (n, (site, paths)) in sites.iter().zip(paths).enumerate() {
            let path = &paths[usize::from(!lens)];
            let (.., tags) = visit_tagged(site, path).await;
            assert!(tags.iter().any(|tag| tag == "site"), "{path}: {tags:?}");
            if n != changed {
                shared.extend(tags);
            }
        }
        // Those of the sites and the type this test made are its own.
        shared.retain(|tag| {
            !tag.contains(kind) && !tenants[1..].iter().any(|t| tag.contains(&t.to_string()))
        });
        counted = purges(&shared).await;
        cached.clear();
        for (site, paths) in sites.iter().zip(paths) {
            let answer = visit_cached(site, &paths[usize::from(!lens)]).await.1;
            cached.push(answer.as_deref() == Some("hit"));
        }
        if cached.iter().all(|hit| *hit) {
            break;
        }
    }
    if lens {
        set_lens(&sites[changed], kind, "full", "second").await;
    } else {
        set_weight(&sites[changed], kind, "first", weight).await;
    }
    settle().await;
    let mut after = Vec::new();
    for (site, paths) in sites.iter().zip(paths) {
        after.push(visit_cached(site, &paths[usize::from(!lens)]).await.1);
    }
    let now = purges(&counted.keys().cloned().collect()).await;
    let purged = now
        .into_iter()
        .filter(|(tag, count)| counted[tag] != *count)
        .map(|(tag, _)| tag)
        .collect();
    let mut seen = Vec::new();
    for (n, (site, paths)) in sites.iter().zip(paths).enumerate() {
        seen.push(Seen {
            was_cached: cached[n],
            still_cached: after[n].as_deref() == Some("hit"),
            drawn_anew: visit(site, &paths[0]).await.contains("vermilion"),
            queued: queued(site, kind).await > 0,
            indexed_again: vectors(tenants[n], kind).await != before[n],
        });
    }
    (seen, purged)
}

/// A lens another server saved for one site is drawn here once its bump
/// arrives, and one a site deleted there is gone.
#[test]
fn another_servers_change_is_drawn_here() {
    run_test(async {
        let site = seed_site("s11other").await;
        let kind = shipped_type("ticket").await;
        let item = make_item(&site, &kind, "Untitled", "ultramarine", "vermilion").await;
        let drawn = async || visit(&site, &format!("/item/{item}")).await;
        assert!(drawn().await.contains("ultramarine"));
        for (sql, first) in [
            (
                "INSERT INTO site_lens_config (tenant_id, item_type, lens, config, changed) \
                 VALUES ($1, $2, 'full', $3, 7)",
                false,
            ),
            (
                "DELETE FROM site_lens_config WHERE tenant_id = $1 AND item_type = $2 AND $3::jsonb IS NOT NULL",
                true,
            ),
        ] {
            sqlx::query(sql)
                .bind(site.tenant)
                .bind(&kind)
                .bind(only("second"))
                .execute(&app().db)
                .await
                .expect("the other server writes");
            bump_tenant(CacheKind::Lenses, site.tenant);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while drawn().await.contains("ultramarine") != first {
                assert!(std::time::Instant::now() < deadline, "never drawn here");
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        }
    });
}

// ---------------------------------------------------------------------------
// New sites, templates, deletion
// ---------------------------------------------------------------------------

/// A new site has the weights and lenses the main site set for its templates, and
/// none of those it set for a type every site has; an adopted type brings both to
/// a site that was there before.
#[test]
fn a_new_site_and_an_adopted_type_bring_both() {
    run_test(async {
        let before = seed_site("s11told").await;
        let network = main_site();
        let kind = type_name("event");
        app()
            .state
            .content_types()
            .create(&kind, "Event", None, settings())
            .await
            .expect("the main site writes a type");
        set_weight(&network, &kind, "second", 'B').await;
        set_lens(&network, &kind, "full", "second").await;
        let common = shipped_type("page").await;
        set_weight(&network, &common, "second", 'B').await;
        set_lens(&network, &common, "full", "second").await;

        let after = seed_site("s11tnew").await;
        let adopted = site_templates::adopt(&app().db, &before.machine, "item_type", &kind, false)
            .await
            .expect("adopt the template");
        assert!(matches!(adopted, site_templates::Adopted::Copied { .. }));
        app().state.content_types().reload_from_db().await.unwrap();
        store::reload(&app().db).await.unwrap();
        for site in [&before, &after] {
            assert_eq!(weights(site, &kind).await, is(&[("second", 'B')]));
            let word = format!("bullace{}", suffix());
            two_items(site, &kind, &word).await;
            assert_eq!(found(site, &word).await, SECOND, "{}", site.host);
            let item = make_item(site, &kind, "Untitled", "ultramarine", "vermilion").await;
            let body = visit(site, &format!("/item/{item}")).await;
            assert!(body.contains("vermilion") && !body.contains("ultramarine"));

            // What it set on a type every site has is its own.
            assert_eq!(weights(site, &common).await, BTreeMap::new());
            let item = make_item(site, &common, "Untitled", "ultramarine", "vermilion").await;
            let body = visit(site, &format!("/item/{item}")).await;
            assert!(body.contains("ultramarine"), "{}", site.host);
        }
        // Again it changes nothing, and with --replace it follows the template.
        let adopt = async |replace| {
            site_templates::adopt(&app().db, &before.machine, "item_type", &kind, replace)
                .await
                .expect("adopt")
        };
        assert_eq!(adopt(false).await, site_templates::Adopted::Unchanged);
        set_weight(&network, &kind, "first", 'B').await;
        assert_eq!(weights(&before, &kind).await, is(&[("second", 'B')]));
        assert!(matches!(
            adopt(true).await,
            site_templates::Adopted::Copied { .. } | site_templates::Adopted::Replaced { .. }
        ));
        assert_eq!(
            weights(&before, &kind).await,
            is(&[("first", 'B'), ("second", 'B')])
        );
    });
}

/// A comment type comes to a site with the content type that names it, and its weights
/// and lenses with it: by adoption, and where a group type a site is given brings the content
/// type.
#[test]
fn a_comment_type_brings_both_however_it_comes() {
    run_test(async {
        let (adopting, given) = (seed_site("s11cad").await, seed_site("s11cgiv").await);
        let network = main_site();
        let (host, comments) = (type_name("talk"), type_name("said"));
        let types = app().state.content_types();
        types
            .create_comment_type(&comments, "Said", None)
            .await
            .expect("the main site writes a comment type");
        for field in ["first", "second"] {
            types
                .add_field(&comments, field, field, "text")
                .await
                .expect("a field of it");
        }
        let mut naming = settings();
        naming["comment_type"] = json!(comments);
        types
            .create(&host, "Talk", None, naming)
            .await
            .expect("a content type that names it");
        set_weight(&network, &comments, "second", 'B').await;
        set_lens(&network, &comments, "full", "second").await;

        site_templates::adopt(&app().db, &adopting.machine, "item_type", &host, false)
            .await
            .expect("adopt the template");
        let club = type_name("club");
        let mut holding = GroupType::new(&club, "Club", GroupVisibility::Public);
        holding.content_types = vec![GroupContentType {
            item_type: host.clone(),
            cardinality: 1,
        }];
        let gone = club.clone();
        defer_cleanup(move || async move {
            let _ = app().state.groups().delete_type(&gone).await;
            let _ = common::remove_type(&app().db, &gone).await;
        });
        app()
            .state
            .groups()
            .save_type(&holding)
            .await
            .expect("a group type of the main site's that holds it");
        site_templates::adopt(&app().db, &given.machine, "group_type", &club, false)
            .await
            .expect("adopt the group type");
        let has = async |tenant: Uuid| {
            let weights = count(OWN_WEIGHTS, tenant, &comments).await;
            (weights, count(OWN_LENSES, tenant, &comments).await)
        };
        let main = has(network.tenant).await;
        assert!(main.0 > 0 && main.1 == 1, "{main:?}");
        for site in [&adopting, &given] {
            assert_eq!(has(site.tenant).await, main, "{}", site.machine);
        }
        types.reload_from_db().await.unwrap();
        store::reload(&app().db).await.unwrap();
    });
}

/// A site's weights and lenses go with the type, and with the site; no other
/// site's do. A shipped type put back as shipped keeps them: the site has it.
#[test]
fn a_sites_weights_and_lenses_go_with_its_type_and_with_the_site() {
    run_test(async {
        let (a, b) = (seed_site("s11da").await, seed_site("s11db").await);
        let kind = type_name("recipe");
        for site in [&a, &b] {
            tenant_scope::scope(
                scope_of(site.tenant),
                app()
                    .state
                    .content_types()
                    .create(&kind, "Recipe", None, settings()),
            )
            .await
            .expect("a type of the site's own");
            set_weight(site, &kind, "first", 'B').await;
            set_lens(site, &kind, "full", "second").await;
        }
        let deleted =
            tenant_scope::scope(scope_of(a.tenant), ItemType::delete(&app().db, &kind)).await;
        assert!(deleted.unwrap());
        assert_eq!(count(OWN_WEIGHTS, a.tenant, &kind).await, 0);
        assert_eq!(count(OWN_LENSES, a.tenant, &kind).await, 0);
        assert!(count(OWN_WEIGHTS, b.tenant, &kind).await > 0);
        assert_eq!(count(OWN_LENSES, b.tenant, &kind).await, 1);

        let common = shipped_type("report").await;
        tenant_scope::scope(scope_of(b.tenant), async {
            app()
                .state
                .content_types()
                .update(&common, "Our report", None, json!({}))
                .await
                .expect("the site changes a shipped type");
        })
        .await;
        set_weight(&b, &common, "first", 'B').await;
        set_lens(&b, &common, "full", "second").await;
        let restored =
            tenant_scope::scope(scope_of(b.tenant), ItemType::restore(&app().db, &common)).await;
        assert!(restored.unwrap().is_some());
        assert_eq!(weights(&b, &common).await, is(&[("first", 'B')]));
        assert_eq!(count(OWN_LENSES, b.tenant, &common).await, 1);

        sqlx::query("DELETE FROM tenant WHERE id = $1")
            .bind(b.tenant)
            .execute(&app().db)
            .await
            .expect("delete the site");
        for kind in [&kind, &common] {
            assert_eq!(count(OWN_WEIGHTS, b.tenant, kind).await, 0);
            assert_eq!(count(OWN_LENSES, b.tenant, kind).await, 0);
        }
    });
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

async fn export(site: &Site, dir: &Path) {
    let storage = DirectConfigStorage::new(app().db.clone()).with_host_mode(true);
    tenant_scope::scope(
        scope_of(site.tenant),
        config_yaml::export_config(&storage, &app().db, dir, true),
    )
    .await
    .unwrap_or_else(|e| panic!("export {}: {e:#}", site.machine));
}

async fn import(site: &Site, dir: &Path, dry_run: bool) -> anyhow::Result<()> {
    let storage = DirectConfigStorage::new(app().db.clone()).with_host_mode(true);
    tenant_scope::scope(
        scope_of(site.tenant),
        config_yaml::import_config(&storage, &app().db, dir, dry_run),
    )
    .await
    .map(|_| ())
}

/// The files of `dir` whose names start with `prefix` and which name `kind`.
fn files(dir: &Path, prefix: &str, kind: &str) -> BTreeMap<String, String> {
    std::fs::read_dir(dir)
        .unwrap()
        .map(|f| f.unwrap().path())
        .filter_map(|p| {
            let name = p.file_name()?.to_str()?.to_string();
            let text = std::fs::read_to_string(&p).unwrap();
            (name.starts_with(prefix) && text.contains(kind)).then_some((name, text))
        })
        .collect()
}

/// A directory of the item type, weight and lens files `site` exports for
/// `kind`.
async fn files_of(site: &Site, kind: &str) -> tempfile::TempDir {
    let whole = tempfile::tempdir().unwrap();
    export(site, whole.path()).await;
    let some = tempfile::tempdir().unwrap();
    for prefix in ["item_type.", "search_field_config.", "lens."] {
        for (name, text) in files(whole.path(), prefix, kind) {
            std::fs::write(some.path().join(name), text).unwrap();
        }
    }
    some
}

/// Two sites export different weights and lenses of one type, and each set
/// imported into another site gives that site what the first had.
#[test]
fn config_carries_each_sites_own() {
    run_test(async {
        let (a, b, to_a, to_b) = (
            seed_site("s11ca").await,
            seed_site("s11cb").await,
            seed_site("s11cc").await,
            seed_site("s11cd").await,
        );
        let kind = shipped_type("ledger").await;
        ship_weight(&app().db, &kind, "second", "C").await;
        ship_lens(&app().db, &kind, "full", only("first")).await;
        store::reload(&app().db).await.unwrap();
        set_weight(&a, &kind, "first", 'B').await;
        set_lens(&a, &kind, "full", "second").await;
        // B weights nothing, and draws a listing its own way.
        tenant_scope::scope(
            scope_of(b.tenant),
            app().state.search().remove_field_config(&kind, "second"),
        )
        .await
        .unwrap();
        set_lens(&b, &kind, "summary", "second").await;

        for (from, to, expected, lenses) in [
            (
                &a,
                &to_a,
                is(&[("first", 'B'), ("second", 'C')]),
                vec!["full"],
            ),
            (&b, &to_b, BTreeMap::new(), vec!["summary"]),
        ] {
            let dir = files_of(from, &kind).await;
            assert_eq!(
                files(dir.path(), "lens.", &kind)
                    .into_keys()
                    .collect::<Vec<_>>(),
                lenses
                    .iter()
                    .map(|l| format!("lens.{kind}.{l}.yml"))
                    .collect::<Vec<_>>(),
                "{} exports its own lenses alone",
                from.machine
            );
            import(to, dir.path(), true).await.expect("a dry run");
            assert_eq!(
                count(OWN_WEIGHTS, to.tenant, &kind).await,
                0,
                "a dry run wrote"
            );
            import(to, dir.path(), false).await.expect("import");
            assert_eq!(weights(to, &kind).await, expected, "{}", from.machine);
            assert_eq!(count(OWN_LENSES, to.tenant, &kind).await, 1);
            assert_eq!(
                files(files_of(to, &kind).await.path(), "lens.", &kind),
                files(dir.path(), "lens.", &kind),
            );
        }
        // Neither import touched another site, nor what is shipped.
        assert_eq!(weights(&main_site(), &kind).await, is(&[("second", 'C')]));
        assert_eq!(count(OWN_LENSES, DEFAULT_TENANT_ID, &kind).await, 0);
    });
}

/// A lens of a type the site does not have is refused before anything is
/// written, by a dry run too.
#[test]
fn a_lens_of_an_unknown_type_is_refused_before_anything_is_written() {
    run_test(async {
        let site = seed_site("s11unknown").await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("lens.s11_nowhere.full.yml"),
            "item_type: s11_nowhere\nlens: full\nfields:\n  - field: title\n",
        )
        .unwrap();
        let kind = type_name("fresh");
        std::fs::write(
            dir.path().join(format!("item_type.{kind}.yml")),
            format!(
                "type: {kind}\nlabel: Fresh\ndescription: null\nhas_title: true\n\
                 title_label: null\nplugin: core\nsettings:\n  fields: []\n"
            ),
        )
        .unwrap();
        for dry_run in [true, false] {
            let refused = import(&site, dir.path(), dry_run).await;
            let message = format!("{:#}", refused.expect_err("an unknown type is refused"));
            assert!(message.contains("s11_nowhere"), "{message}");
            let written = tenant_scope::scope(
                scope_of(site.tenant),
                ItemType::find_by_type(&app().db, &kind),
            )
            .await
            .unwrap();
            assert!(written.is_none(), "half of the set was written");
        }
    });
}

/// Take the field `second` from the shipped type `kind`.
async fn lose_second(kind: &str) {
    sqlx::query("UPDATE item_type SET settings = $2 WHERE type = $1")
        .bind(kind)
        .bind(json!({ "fields": [text_field("first")] }))
        .execute(&app().db)
        .await
        .unwrap();
}

/// A stored lens may name a field its type has lost since. An export that holds it
/// goes back in, whether the unchanged files are left out or not; a lens changed in
/// the set is still judged.
#[test]
fn an_unchanged_lens_of_a_lost_field_stops_no_import() {
    run_test(async {
        let kind = shipped_type("gamma").await;
        let site = seed_site("s11gamma").await;
        for site in [&site, &main_site()] {
            set_lens(site, &kind, "full", "second").await;
        }
        lose_second(&kind).await;
        for site in [&site, &main_site()] {
            let dir = files_of(site, &kind).await;
            for skip in [false, true] {
                for dry_run in [true, false] {
                    let storage = DirectConfigStorage::new(app().db.clone()).with_host_mode(true);
                    let done = tenant_scope::scope(scope_of(site.tenant), async {
                        if skip {
                            config_yaml::import_changed_config(
                                &storage,
                                &app().db,
                                dir.path(),
                                dry_run,
                            )
                            .await
                        } else {
                            config_yaml::import_config(&storage, &app().db, dir.path(), dry_run)
                                .await
                        }
                    })
                    .await;
                    if let Err(e) = done {
                        panic!("{}, skip {skip}, dry run {dry_run}: {e:#}", site.machine);
                    }
                }
            }
            let file = dir.path().join(format!("lens.{kind}.full.yml"));
            let text = std::fs::read_to_string(&file).unwrap();
            assert!(text.contains("second"), "{text}");
            std::fs::write(&file, text.replace("label: hidden", "label: above")).unwrap();
            let refused = import(site, dir.path(), true).await;
            let message = format!("{:#}", refused.expect_err("a changed lens is judged"));
            assert!(message.contains("second"), "{message}");
        }
    });
}

/// The lists of lenses to choose from hold what is shipped and what the site has
/// of its own: neither another site's names nor those the operator used before each
/// site had its own, which a stored setting may still name.
#[test]
fn the_lists_of_lenses_offer_no_name_of_another_site() {
    run_test(async {
        let (site, other) = (seed_site("s11list").await, seed_site("s11other").await);
        let kind = shipped_type("choice").await;
        let name = |what: &str| format!("{what}_{}", suffix());
        let (shipped, own, others, old, chosen) = (
            name("shipped"),
            name("own"),
            name("others"),
            name("old"),
            name("chosen"),
        );
        ship_lens(&app().db, &kind, &shipped, only("first")).await;
        for lens in [&old, &chosen] {
            sqlx::query(
                "INSERT INTO lens_config (item_type, lens, config, changed, superseded) \
                 VALUES ($1, $2, $3, 1, true)",
            )
            .bind(&kind)
            .bind(lens)
            .bind(only("first"))
            .execute(&app().db)
            .await
            .unwrap();
        }
        set_lens(&site, &kind, &own, "first").await;
        set_lens(&other, &kind, &others, "first").await;
        store::reload(&app().db).await.unwrap();

        // A listing drawn through an old name keeps it, and shows it.
        let id = format!("s11_chosen_{}", suffix());
        let query = serde_json::from_value(json!({
            "query_id": id, "label": "Chosen", "description": null,
            "definition": { "base_table": "item", "item_type": kind },
            "display": { "format": "list", "row": { "lens": chosen } },
            "plugin": "core",
        }))
        .unwrap();
        tenant_scope::scope(
            scope_of(site.tenant),
            app().state.gather().register_query(query),
        )
        .await
        .expect("save the listing");

        let owner = Browser::owner_of(&site).await;
        let editor = |page: String| {
            [&shipped, &own, &others, &old, &chosen]
                .map(|lens| page.contains(&format!("\"lens:{lens}\"")))
        };
        assert_eq!(
            editor(owner.page("/admin/gather/create").await),
            [true, true, false, false, false],
            "a new listing's rows"
        );
        assert_eq!(
            editor(owner.page(&format!("/admin/gather/{id}/edit")).await),
            [true, true, false, false, true],
            "a stored listing's rows"
        );
        let components = owner.page("/api/v1/page-builder/components").await;
        let components: Value = serde_json::from_str(&components).unwrap();
        let offered: BTreeSet<&str> = components["lenses"]
            .as_array()
            .unwrap()
            .iter()
            .map(|l| l["value"].as_str().unwrap())
            .collect();
        assert_eq!(
            [&shipped, &own, &others, &old].map(|lens| offered.contains(lens.as_str())),
            [true, true, false, false],
            "a component's references"
        );
        // A stored setting that names one is as good as before.
        let known = tenant_scope::scope(scope_of(site.tenant), async {
            trovato_kernel::display::lens::lens_names()
        })
        .await;
        assert!(known.contains(&old) && !known.contains(&others));
    });
}
