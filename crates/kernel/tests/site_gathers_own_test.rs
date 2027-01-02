#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every site has its own gathers (hosted tenancy part S7,
//! `docs/design/hosted-tenancy.md`, "What S7 built").
//!
//! A gather is known by its site and its id. A site is served its own gathers
//! and the catalogue's, its own first; the first change of a catalogue gather
//! gives the site a copy, which replaces it whole on that site alone, its
//! addresses too, and can be put back as shipped. A gather the main site wrote
//! is served there alone; a template is copied into each new site.
//!
//! The tests share one `host` mode app on a scratch database of this file's
//! own, because they change gathers on the main site too. Requires Postgres and
//! Redis.

mod common;

use std::path::Path;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, extract_cookies, form_fields, run_test};
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml as config_yaml;
use trovato_kernel::gather::GatherQuery;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItem, User};
use trovato_kernel::plugin::site_plugins::{self, SitePolicy};
use trovato_kernel::services::{site_templates, tenant_service};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use trovato_kernel::tools::{self, Channel, Mode, Principal};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg57s7-test.invalid";
const BASE_DOMAIN: &str = "bg57s7-test.invalid";
const PASSWORD: &str = "test-password-123";

// ---------------------------------------------------------------------------
// The app, its sites and their gathers
// ---------------------------------------------------------------------------

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// Which plugins a site runs is one record per process, which every server in it
/// reads from its own database (`plugin::site_plugins`). The test that starts servers
/// on another database and the one that switches a plugin take turns.
static SITE_PLUGINS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let db = common::migrated_db::migrated_scratch_db("bg57s7_app").await;
                let url = db.url();
                db.drop_at_exit();
                site_app_on(url).await
            })
        })
        .join()
        .expect("host mode test app init thread panicked")
    })
}

/// A `host` mode server on the database at `url` that serves the gathers' own
/// addresses, as `main.rs` does.
async fn site_app_on(url: String) -> TestApp {
    TestApp::for_site(move |config| {
        config.database_url = url;
        config.database_max_connections = 10;
        config.runtime.tenant_resolution = TenantResolution::Host;
        config.runtime.network_host = Some(NETWORK_HOST.to_string());
        config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
        config.site_url = format!("https://{NETWORK_HOST}");
        config.runtime.page_cache.ttl_secs = 300;
        config.runtime.edge_cache.max_age = 60;
        config.runtime.edge_cache.s_maxage = 600;
    })
    .await
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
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
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(&host).map(|t| t.id) != Some(created.tenant.id) {
        assert!(std::time::Instant::now() < deadline, "{host} never routed");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    User::update_password(&app.db, created.owner_id, PASSWORD)
        .await
        .expect("set the owner's password");
    Site {
        host,
        tenant: created.tenant.id,
        machine,
        owner: created.owner_id,
    }
}

/// Run `work` as a request on `site`'s host would.
async fn on<F: std::future::Future>(site: &Site, work: F) -> F::Output {
    tenant_scope::scope(scope_of(site.tenant), Box::pin(work)).await
}

/// A gather of the pages whose title has `words` in it, served at `/{path}` and
/// `/rss/{path}.xml` when a path is given.
fn listing(id: &str, label: &str, words: &str, path: Option<&str>) -> GatherQuery {
    let mut display = json!({ "items_per_page": 50 });
    if let Some(path) = path {
        display["routes"] = json!([{ "path": format!("/{path}"), "params": [] }]);
        display["feed"] = json!({
            "path": format!("/rss/{path}.xml"), "title": label, "items": 50,
        });
    }
    serde_json::from_value(json!({
        "query_id": id, "label": label, "description": null,
        "definition": {
            "base_table": "item", "item_type": "page",
            "filters": [{ "field": "title", "operator": "contains", "value": words }],
            "sorts": [{ "field": "title", "direction": "asc" }],
        },
        "display": display, "plugin": "admin",
    }))
    .expect("a gather")
}

/// Store `gather` as a plugin's migration does: the catalogue's, of `plugin`.
async fn ship_to(pool: &PgPool, gather: &GatherQuery, plugin: &str) {
    sqlx::query(
        "INSERT INTO gather_query (query_id, label, description, definition, display, plugin, \
                                   created, changed) \
         VALUES ($1, $2, $3, $4, $5, $6, 1, 1) \
         ON CONFLICT (query_id) DO UPDATE SET definition = EXCLUDED.definition, \
             display = EXCLUDED.display, plugin = EXCLUDED.plugin, changed = EXCLUDED.changed",
    )
    .bind(&gather.query_id)
    .bind(&gather.label)
    .bind(&gather.description)
    .bind(serde_json::to_value(&gather.definition).unwrap())
    .bind(serde_json::to_value(&gather.display).unwrap())
    .bind(plugin)
    .execute(pool)
    .await
    .expect("a released plugin migration runs");
}

/// [`ship_to`] on the shared app, known to it.
async fn ship(gather: &GatherQuery, plugin: &str) {
    ship_to(&app().db, gather, plugin).await;
    reload().await;
}

async fn reload() {
    app()
        .state
        .gather()
        .reload_from_db()
        .await
        .expect("read the gathers again");
}

async fn save(site: &Site, gather: GatherQuery) -> anyhow::Result<()> {
    on(site, app().state.gather().register_query(gather)).await
}

/// The label of the gather `id` as `site` is served it.
async fn label(site: &Site, id: &str) -> Option<String> {
    on(site, async {
        app().state.gather().get_query(id).map(|g| g.label)
    })
    .await
}

/// What the catalogue's row `id` holds.
async fn shipped_row(id: &str) -> Option<Value> {
    sqlx::query_scalar("SELECT to_jsonb(g) FROM gather_query g WHERE query_id = $1")
        .bind(id)
        .fetch_optional(&app().db)
        .await
        .unwrap()
}

/// The sites with a template origin for the gather `id`.
async fn origins(id: &str) -> Vec<Uuid> {
    sqlx::query_scalar(
        "SELECT tenant_id FROM template_origin WHERE kind = 'gather' AND template_id = $1",
    )
    .bind(id)
    .fetch_all(&app().db)
    .await
    .unwrap()
}

async fn make_page(site: &Site, title: &str) {
    let input = CreateItem {
        item_type: "page".to_string(),
        title: title.to_string(),
        author_id: site.owner,
        status: Some(1),
        promote: None,
        sticky: None,
        fields: Some(json!({})),
        stage_id: Some(LIVE_STAGE_ID),
        language: Some("en".to_string()),
        log: None,
    };
    on(site, app().state.items().create(input, &admin()))
        .await
        .expect("a page");
}

/// Three pages on `site`, whose titles are `mark` and a word of [`WORDS`].
async fn three_pages(site: &Site, mark: &str) {
    for word in WORDS {
        make_page(site, &format!("{mark} {word}")).await;
    }
}

const WORDS: [&str; 3] = ["alder", "beech", "cedar"];

/// Which of the three pages `text` names.
fn named(text: &str, mark: &str) -> Vec<&'static str> {
    WORDS
        .into_iter()
        .filter(|word| text.contains(&format!("{mark} {word}")))
        .collect()
}

/// What `gather_run` answers on `site` as its owner.
async fn run_tool(site: &Site, id: &str) -> String {
    let principal = if site.tenant == DEFAULT_TENANT_ID {
        let name = format!("bg57s7_tool_{}", suffix());
        app()
            .create_test_admin(&name, PASSWORD, &format!("{name}@example.com"))
            .await;
        common::user_id_of(app(), &name).await
    } else {
        site.owner
    };
    match on(
        site,
        tools::invoke(
            &app().state,
            &Principal::session(principal),
            Channel::Form,
            "gather_run",
            json!({ "query_id": id }),
            Mode::Execute,
        ),
    )
    .await
    {
        Ok(answer) => answer.into_value().to_string(),
        Err(e) => format!("refused: {e:?}"),
    }
}

// ---------------------------------------------------------------------------
// Somebody at a browser
// ---------------------------------------------------------------------------

struct Browser {
    host: String,
    ip: String,
    cookies: String,
}

impl Browser {
    /// The owner of `site` signed in, or an administrator on the main site.
    async fn owner_of(site: &Site) -> Self {
        let name = if site.tenant == DEFAULT_TENANT_ID {
            let name = format!("bg57s7_admin_{}", suffix());
            app()
                .create_test_admin(&name, PASSWORD, &format!("{name}@example.com"))
                .await;
            name
        } else {
            "owner".to_string()
        };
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
                        json!({ "username": name, "password": PASSWORD }).to_string(),
                    ))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK, "sign {name} in");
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

    async fn get(&self, path: &str) -> (StatusCode, String) {
        self.send(Request::get(path), String::new()).await
    }

    async fn page(&self, path: &str) -> String {
        let (status, body) = self.get(path).await;
        assert_eq!(status, StatusCode::OK, "{} {path}: {body}", self.host);
        body
    }

    async fn post(&self, path: &str, fields: String) -> (StatusCode, String) {
        self.send(
            Request::post(path).header("content-type", "application/x-www-form-urlencoded"),
            fields,
        )
        .await
    }

    /// Open `path` and post its form `form` back to it with `fields`.
    async fn submit(&self, path: &str, form: &str, fields: &str) -> (StatusCode, String) {
        let mut body = form_fields(&self.page(path).await, form);
        body.push('&');
        body.push_str(fields);
        self.send(
            Request::post(path).header("content-type", "application/x-www-form-urlencoded"),
            body,
        )
        .await
    }
}

// ---------------------------------------------------------------------------
// A site's own gathers beside the catalogue's
// ---------------------------------------------------------------------------

/// Two sites and the main site each change one shipped gather: each site's page,
/// feed, tile, API and tool show its own, a site that changed nothing shows what
/// is shipped, and the catalogue's row is as it was.
#[test]
fn each_site_changes_a_shipped_gather_for_itself_alone() {
    run_test(async {
        let (a, b, untouched, network) = (
            seed_site("s7a").await,
            seed_site("s7b").await,
            seed_site("s7c").await,
            main_site(),
        );
        let mark = format!("s7mark{}", suffix());
        let (id, path) = (
            format!("s7_trees_{}", suffix()),
            format!("trees-{}", suffix()),
        );
        let frame = format!("s7_frame_{}", suffix());
        ship(&listing(&id, "Trees", &mark, Some(&path)), "core").await;
        ship(&listing(&frame, "Frame", "no such title", None), "core").await;
        let before = shipped_row(&id).await;

        let expected = [
            (&a, "Trees of A", vec!["alder"]),
            (&b, "Trees of B", vec!["beech"]),
            (&network, "Trees of the main site", vec!["cedar"]),
            (&untouched, "Trees", WORDS.to_vec()),
        ];
        for (site, label, words) in &expected {
            three_pages(site, &mark).await;
            common::tiles::put(
                &app().db,
                site.tenant,
                json!({
                    "machine_name": format!("s7_tile_{}", suffix()), "label": "Our trees",
                    "tile_type": "gather_query", "config": { "query_id": id, "items": 10 },
                }),
            )
            .await;
            if words.len() == 1 {
                let words = format!("{mark} {}", words[0]);
                save(site, listing(&id, label, &words, Some(&path)))
                    .await
                    .unwrap_or_else(|e| panic!("{} changes the gather: {e:#}", site.machine));
            }
        }
        assert_eq!(shipped_row(&id).await, before, "the shipped row changed");

        for after_reload in [false, true] {
            if after_reload {
                reload().await;
            }
            for (site, name, words) in &expected {
                let on = format!("{}, after a reload: {after_reload}", site.machine);
                assert_eq!(label(site, &id).await.as_deref(), Some(*name), "{on}");
                let browser = Browser::owner_of(site).await;
                for address in [
                    format!("/{path}"),
                    format!("/gather/{id}"),
                    format!("/rss/{path}.xml"),
                    format!("/rss/{path}.atom"),
                    format!("/api/v1/query/{id}/execute"),
                    // A page that lists none of them itself: the tile.
                    format!("/gather/{frame}"),
                ] {
                    let body = browser.page(&address).await;
                    assert_eq!(&named(&body, &mark), words, "{address} on {on}");
                    for (_, other, _) in &expected {
                        if other != name && !name.starts_with(other) {
                            assert!(!body.contains(other), "{other} at {address} on {on}");
                        }
                    }
                }
                let answer = run_tool(site, &id).await;
                assert_eq!(&named(&answer, &mark), words, "the tool on {on}: {answer}");
            }
        }
    });
}

/// Two sites write a gather of one new id, one of them at an address the other's
/// has too: each address shows each site its own, and no other site has it.
#[test]
fn two_sites_write_gathers_of_one_id_and_address() {
    run_test(async {
        let (a, b, other) = (
            seed_site("s7ida").await,
            seed_site("s7idb").await,
            seed_site("s7idc").await,
        );
        let mark = format!("s7same{}", suffix());
        let (id, path) = (
            format!("s7_ours_{}", suffix()),
            format!("ours-{}", suffix()),
        );
        for (site, word) in [(&a, "alder"), (&b, "beech")] {
            three_pages(site, &mark).await;
            save(
                site,
                listing(&id, word, &format!("{mark} {word}"), Some(&path)),
            )
            .await
            .unwrap_or_else(|e| panic!("{} writes its gather: {e:#}", site.machine));
        }
        // And one of another id at the other's first address is each site's own
        // business too, but not twice on one site.
        let clash = listing(&format!("{id}_2"), "Second", &mark, Some(&path));
        for (site, word) in [(&a, "alder"), (&b, "beech")] {
            let browser = Browser::owner_of(site).await;
            for address in [format!("/{path}"), format!("/rss/{path}.xml")] {
                let body = browser.page(&address).await;
                assert_eq!(named(&body, &mark), [word], "{address} on {}", site.machine);
            }
            // The form refuses it on its own site.
            let mut fields =
                form_fields(&browser.page("/admin/gather/create").await, "gather-form");
            fields = filled(&fields, &clash);
            let (status, body) = browser.post("/admin/gather/create", fields).await;
            assert!(
                status != StatusCode::SEE_OTHER && body.contains(&path),
                "{}: a second gather at one address was saved: {status}",
                site.machine
            );
        }
        let browser = Browser::owner_of(&other).await;
        assert_eq!(
            browser.get(&format!("/{path}")).await.0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(label(&other, &id).await, None);
        // One site's goes, and the other's stays.
        assert!(
            on(&a, app().state.gather().delete_query(&id))
                .await
                .unwrap()
        );
        assert_eq!(label(&a, &id).await, None);
        assert_eq!(label(&b, &id).await.as_deref(), Some("beech"));
    });
}

/// A copy with another address answers there and not at the catalogue's, and one
/// with none answers at none, on its site alone.
#[test]
fn a_copy_answers_only_at_its_own_addresses() {
    run_test(async {
        let (moved, bare, plain) = (
            seed_site("s7mv").await,
            seed_site("s7no").await,
            seed_site("s7pl").await,
        );
        let id = format!("s7_moves_{}", suffix());
        let (old, new) = (format!("old-{}", suffix()), format!("new-{}", suffix()));
        ship(&listing(&id, "Moves", "s7", Some(&old)), "core").await;
        save(&moved, listing(&id, "Moved", "s7", Some(&new)))
            .await
            .unwrap();
        save(&bare, listing(&id, "Bare", "s7", None)).await.unwrap();
        for after_reload in [false, true] {
            if after_reload {
                reload().await;
            }
            for (site, at_old, at_new) in [
                (&moved, StatusCode::NOT_FOUND, StatusCode::OK),
                (&bare, StatusCode::NOT_FOUND, StatusCode::NOT_FOUND),
                (&plain, StatusCode::OK, StatusCode::NOT_FOUND),
            ] {
                let browser = Browser::owner_of(site).await;
                for (path, expected) in [(&old, at_old), (&new, at_new)] {
                    for address in [
                        format!("/{path}"),
                        format!("/rss/{path}.xml"),
                        format!("/rss/{path}.atom"),
                    ] {
                        let (status, _) = browser.get(&address).await;
                        assert_eq!(
                            status, expected,
                            "{address} on {}, after a reload: {after_reload}",
                            site.machine
                        );
                    }
                }
            }
        }
    });
}

/// A gather the main site wrote answers nowhere else. A template is copied into a
/// site made later, and into one made before when it adopts it, each recording
/// where it came from; the main site's later change reaches neither.
#[test]
fn a_main_written_gather_is_the_main_sites_and_a_template_is_copied() {
    run_test(async {
        let network = main_site();
        let before = seed_site("s7old").await;
        let (id, kept) = (
            format!("s7_tpl_{}", suffix()),
            format!("s7_kept_{}", suffix()),
        );
        let path = format!("tpl-{}", suffix());
        let browser = Browser::owner_of(&network).await;
        for (query, template) in [
            (listing(&id, "Template", "s7", Some(&path)), true),
            (listing(&kept, "Kept", "s7", None), false),
        ] {
            let page = browser.page("/admin/gather/create").await;
            assert!(page.contains("Copy to new sites"), "no choice: {page}");
            let mut fields = form_fields(&page, "gather-form");
            fields = filled(&fields, &query);
            fields = without(&fields, "template");
            if template {
                fields.push_str("&template=1");
            }
            let (status, body) = browser.post("/admin/gather/create", fields).await;
            assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        }
        let after = seed_site("s7new").await;
        reload().await;
        assert_eq!(label(&network, &id).await.as_deref(), Some("Template"));
        assert_eq!(label(&before, &id).await, None, "a site reads a template");
        assert_eq!(
            Browser::owner_of(&before)
                .await
                .get(&format!("/{path}"))
                .await
                .0,
            StatusCode::NOT_FOUND
        );
        assert_eq!(label(&after, &id).await.as_deref(), Some("Template"));
        assert_eq!(label(&after, &kept).await, None, "no template was copied");
        assert!(
            shipped_row(&id).await.is_none(),
            "a main site's gather is in the catalogue"
        );

        let adopt = async |id: &str, replace: bool| {
            let done =
                site_templates::adopt(&app().db, &before.machine, "gather", id, replace).await;
            reload().await;
            done
        };
        assert!(matches!(
            adopt(&id, false).await.expect("adopt the template"),
            site_templates::Adopted::Copied { .. }
        ));
        assert_eq!(label(&before, &id).await.as_deref(), Some("Template"));
        assert!(adopt(&kept, false).await.is_err(), "no template");
        assert!(adopt("blog_listing", false).await.is_err(), "no template");
        let recorded = origins(&id).await;
        for site in [&before, &after] {
            assert!(recorded.contains(&site.tenant), "{}", site.machine);
        }
        assert_eq!(
            adopt(&id, false).await.unwrap(),
            site_templates::Adopted::Unchanged
        );

        save(&network, listing(&id, "Changed", "s7", Some(&path)))
            .await
            .unwrap();
        reload().await;
        assert_eq!(label(&network, &id).await.as_deref(), Some("Changed"));
        for site in [&before, &after] {
            assert_eq!(label(site, &id).await.as_deref(), Some("Template"));
        }
        assert!(matches!(
            adopt(&id, true).await.expect("take it again"),
            site_templates::Adopted::Replaced { .. }
        ));
        assert_eq!(label(&before, &id).await.as_deref(), Some("Changed"));
        assert_eq!(label(&after, &id).await.as_deref(), Some("Template"));
        // Still a template after it was changed without the form.
        let third = seed_site("s7third").await;
        reload().await;
        assert_eq!(label(&third, &id).await.as_deref(), Some("Changed"));
    });
}

/// A site's owner opens a shipped gather and changes it on the screen, is told it
/// is changed, and puts it back after a page that asks; the other sites see none
/// of it. A gather no shipped one covers is deleted on its site alone, and a
/// shipped one cannot be deleted.
#[test]
fn putting_back_and_deleting_change_one_site() {
    run_test(async {
        let (a, b) = (seed_site("s7back").await, seed_site("s7stay").await);
        let network = main_site();
        let id = format!("s7_back_{}", suffix());
        ship(&listing(&id, "Shipped words", "s7", None), "core").await;
        for site in [&b, &network] {
            save(site, listing(&id, "Another's words", "s7", None))
                .await
                .unwrap();
        }
        let browser = Browser::owner_of(&a).await;
        let edit = format!("/admin/gather/{id}/edit");
        let restore = format!("/admin/gather/{id}/restore");
        let page = browser.page(&edit).await;
        assert!(!page.contains(&restore), "nothing to put back yet");
        assert!(
            !page.contains("Copy to new sites"),
            "the main site's choice"
        );
        assert_eq!(browser.get(&restore).await.0, StatusCode::NOT_FOUND);
        assert!(browser.page("/admin/gather").await.contains(&edit));
        assert_eq!(
            browser.get(&format!("/admin/gather/{id}/delete")).await.0,
            StatusCode::NOT_FOUND,
            "a shipped gather is not the site's to delete"
        );
        assert!(
            !on(&a, app().state.gather().delete_query(&id))
                .await
                .unwrap(),
            "a site deleted a shipped gather"
        );

        let fields = filled(
            &form_fields(&page, "gather-form"),
            &listing(&id, "Words of A", "s7", None),
        );
        let (status, body) = browser
            .post(&format!("/admin/gather/{id}/save"), fields)
            .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(label(&a, &id).await.as_deref(), Some("Words of A"));
        for page in [edit.as_str(), "/admin/gather"] {
            assert!(browser.page(page).await.contains(&restore), "{page}");
        }
        let asked = browser.page(&restore).await;
        assert!(asked.contains("Shipped words"), "{asked}");
        assert_eq!(
            label(&a, &id).await.as_deref(),
            Some("Words of A"),
            "asked only"
        );
        let (status, body) = browser.submit(&restore, "gather_restore_form", "").await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(label(&a, &id).await.as_deref(), Some("Shipped words"));
        for site in [&b, &network] {
            assert_eq!(label(site, &id).await.as_deref(), Some("Another's words"));
        }

        // The same with the tool, which the JSON API, MCP and the assistant call.
        save(&a, listing(&id, "Again", "s7", None)).await.unwrap();
        let put_back = async || {
            on(
                &a,
                tools::invoke(
                    &app().state,
                    &Principal::session(a.owner),
                    Channel::Form,
                    "gather_restore",
                    json!({ "query_id": id }),
                    Mode::Execute,
                ),
            )
            .await
        };
        put_back().await.expect("put back with the tool");
        assert_eq!(label(&a, &id).await.as_deref(), Some("Shipped words"));
        assert!(put_back().await.is_err(), "nothing is left to put back");

        let own = format!("s7_own_{}", suffix());
        for site in [&a, &b] {
            save(site, listing(&own, "Own", "s7", None)).await.unwrap();
        }
        assert_eq!(
            browser.get(&format!("/admin/gather/{own}/restore")).await.0,
            StatusCode::NOT_FOUND
        );
        let (status, body) = browser
            .submit(
                &format!("/admin/gather/{own}/delete"),
                "gather_delete_form",
                "",
            )
            .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        reload().await;
        assert_eq!(label(&a, &own).await, None);
        assert_eq!(label(&b, &own).await.as_deref(), Some("Own"));
    });
}

/// A gather put back takes no address another gather of the site has taken since.
#[test]
fn putting_back_refuses_an_address_taken_since() {
    run_test(async {
        let site = seed_site("s7taken").await;
        let (id, path) = (
            format!("s7_take_{}", suffix()),
            format!("take-{}", suffix()),
        );
        ship(&listing(&id, "Shipped", "s7", Some(&path)), "core").await;
        save(&site, listing(&id, "Ours", "s7", None)).await.unwrap();
        let second = format!("{id}_2");
        save(&site, listing(&second, "Second", "s7", Some(&path)))
            .await
            .unwrap();
        let browser = Browser::owner_of(&site).await;
        let restore = format!("/admin/gather/{id}/restore");
        let (status, body) = browser.submit(&restore, "gather_restore_form", "").await;
        assert!(
            status == StatusCode::CONFLICT && body.contains(&second),
            "{status}: {body}"
        );
        assert_eq!(label(&site, &id).await.as_deref(), Some("Ours"));
        let page = browser.page(&format!("/{path}")).await;
        assert!(page.contains("Second"));
    });
}

/// A site's copy of a plugin's gather goes from the site with the plugin, and is
/// there again as the site left it when the plugin comes back.
#[test]
fn a_copy_of_a_plugins_gather_goes_and_comes_with_the_plugin() {
    run_test(async {
        const PLUGIN: &str = "s7_probe_plugin";
        let _turn = SITE_PLUGINS.lock().await;
        let site = seed_site("s7plug").await;
        trovato_kernel::plugin::status::install_plugin(&app().db, PLUGIN, "1.0.0")
            .await
            .unwrap();
        site_plugins::set_policy(&app().db, PLUGIN, SitePolicy::SiteChoice)
            .await
            .unwrap();
        let switch = async |on: bool| {
            site_plugins::set_for_site(&app().db, &site.machine, PLUGIN, on)
                .await
                .unwrap();
            site_plugins::reload(&app().db).await.unwrap();
        };
        switch(true).await;
        let (id, path) = (
            format!("s7_plug_{}", suffix()),
            format!("plug-{}", suffix()),
        );
        ship(&listing(&id, "Plugin's", "s7", Some(&path)), PLUGIN).await;
        save(&site, listing(&id, "Copy", "s7", Some(&path)))
            .await
            .unwrap();
        let browser = Browser::owner_of(&site).await;
        for (on, label_now, status) in [
            (true, Some("Copy"), StatusCode::OK),
            (false, None, StatusCode::NOT_FOUND),
            (true, Some("Copy"), StatusCode::OK),
        ] {
            switch(on).await;
            reload().await;
            assert_eq!(label(&site, &id).await.as_deref(), label_now, "on: {on}");
            assert_eq!(
                browser.get(&format!("/gather/{id}")).await.0,
                status,
                "on: {on}"
            );
        }
    });
}

/// A released plugin migration writes `gather_query` by id: it still runs, its
/// change reaches the sites that changed nothing, and no site's copy.
#[test]
fn a_plugin_migration_changes_no_sites_copy() {
    run_test(async {
        let (changed, plain) = (seed_site("s7mg").await, seed_site("s7mp").await);
        let id = format!("s7_mig_{}", suffix());
        ship(&listing(&id, "First", "alder", None), "core").await;
        save(&changed, listing(&id, "Ours", "beech", None))
            .await
            .unwrap();
        ship(&listing(&id, "First", "cedar", None), "core").await;
        sqlx::query(
            "UPDATE gather_query SET display = display || '{\"header\": \"Newer\"}' \
             WHERE query_id = $1",
        )
        .bind(&id)
        .execute(&app().db)
        .await
        .unwrap();
        reload().await;
        let read = async |site: &Site| {
            on(site, async {
                let gather = app().state.gather().get_query(&id).expect("the gather");
                (
                    gather.label,
                    gather.display.header,
                    serde_json::to_value(gather.definition.filters).unwrap()[0]["value"].clone(),
                )
            })
            .await
        };
        assert_eq!(read(&changed).await, ("Ours".into(), None, json!("beech")));
        assert_eq!(
            read(&plain).await,
            ("First".into(), Some("Newer".into()), json!("cedar"))
        );
    });
}

/// The listing of a site's gathers in the screens of a tile and in the sitemap of
/// pages is the site's, its own copies in place of the shipped ones.
#[test]
fn the_choices_and_the_sitemap_name_each_gather_once() {
    run_test(async {
        let site = seed_site("s7list").await;
        let id = format!("s7_list_{}", suffix());
        ship(&listing(&id, "Shipped name", "s7", None), "core").await;
        save(&site, listing(&id, "Our name", "s7", None))
            .await
            .unwrap();
        let browser = Browser::owner_of(&site).await;
        let list = browser.page("/admin/gather?q=s7_list").await;
        assert!(list.contains("Our name") && !list.contains("Shipped name"));
        assert_eq!(list.matches(&format!("<code>{id}</code>")).count(), 1);
        let offered = on(&site, async {
            trovato_kernel::services::tile_edit::gathers(&app().state)
        })
        .await;
        let ours: Vec<_> = offered.iter().filter(|(query, _)| *query == id).collect();
        assert_eq!(ours, [&(id.clone(), "Our name".to_string())]);
    });
}

/// A clone has none of its source's addresses, for a shipped gather and for the
/// site's own, on a site and on the main site: the page and the feed stay the
/// source's, and the clone answers at its own id.
#[test]
fn a_clone_takes_no_address_of_its_source() {
    run_test(async {
        let shipped = format!("s7_clone_{}", suffix());
        let shipped_at = format!("clone-{}", suffix());
        let addressed = |id: &str, label: &str, path: &str| {
            let mut gather = listing(id, label, "s7", Some(path));
            gather.display.canonical_url = Some(format!("/{path}"));
            let feed = gather.display.feed.as_mut().unwrap();
            feed.paths = vec![format!("/rss/{path}-more.xml")];
            gather
        };
        ship(&addressed(&shipped, "Shipped source", &shipped_at), "core").await;
        for site in [seed_site("s7cl").await, main_site()] {
            let (own, own_at) = (
                format!("s7_cloned_{}", suffix()),
                format!("cloned-{}", suffix()),
            );
            save(&site, addressed(&own, "Own source", &own_at))
                .await
                .expect("the site's own gather");
            let browser = Browser::owner_of(&site).await;
            for (id, label, path) in [
                (&shipped, "Shipped source", &shipped_at),
                (&own, "Own source", &own_at),
            ] {
                let form = form_fields(
                    &browser.page(&format!("/admin/gather?q={id}")).await,
                    "gather_clone_form",
                );
                let (status, body) = browser
                    .post(&format!("/admin/gather/{id}/clone"), form)
                    .await;
                assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
                let clone = on(&site, async {
                    app()
                        .state
                        .gather()
                        .list_queries()
                        .into_iter()
                        .find(|g| g.query_id.starts_with(&format!("{id}-copy-")))
                })
                .await
                .expect("the clone");
                let copy = format!("{label} (copy)");
                assert_eq!(clone.label, copy);
                reload().await;
                for address in [
                    format!("/{path}"),
                    format!("/rss/{path}.xml"),
                    format!("/rss/{path}.atom"),
                    format!("/rss/{path}-more.xml"),
                ] {
                    let body = browser.page(&address).await;
                    assert!(body.contains(label), "{address}: {body}");
                    assert!(!body.contains(&copy), "the clone is at {address}");
                }
                let body = browser.page(&format!("/gather/{}", clone.query_id)).await;
                assert!(body.contains(&copy), "{body}");
            }
        }
    });
}

/// What a field's screens and the gather editor say of the listings that use the
/// field is about the site's own alone: another site's gather changes nothing there,
/// and is not told of. The index it asks for is made all the same.
#[test]
fn a_fields_screens_tell_nothing_of_another_sites_gather() {
    run_test(async {
        let (a, b) = (seed_site("s7fa").await, seed_site("s7fb").await);
        let kind = format!("s7_kind_{}", suffix());
        let settings = json!({ "fields": [{
            "field_name": "field_cost", "field_type": "Integer", "label": "Cost",
            "required": false, "cardinality": 1, "settings": {}
        }] });
        for site in [&a, &b] {
            sqlx::query(
                "INSERT INTO site_item_type (tenant_id, type, label, plugin, settings) \
                 VALUES ($1, $2, $2, 'admin', $3)",
            )
            .bind(site.tenant)
            .bind(&kind)
            .bind(&settings)
            .execute(&app().db)
            .await
            .expect("the site's own type");
        }
        // The main site's too: an index is made of a field its type has.
        sqlx::query(
            "INSERT INTO item_type (type, label, plugin, settings, template) \
             VALUES ($1, $1, 'admin', $2, TRUE)",
        )
        .bind(&kind)
        .bind(&settings)
        .execute(&app().db)
        .await
        .expect("the main site's type");
        app().state.content_types().reload_from_db().await.unwrap();
        let sorted = |id: String| {
            let mut gather = listing(&id, "By cost", "x", None);
            gather.definition.item_type = Some(kind.clone());
            gather.definition.sorts = serde_json::from_value(
                json!([{ "field": "fields.field_cost", "direction": "asc" }]),
            )
            .unwrap();
            gather
        };
        let browser = Browser::owner_of(&a).await;
        let fields = format!("/admin/structure/types/{kind}/fields");
        let form = format!("{fields}/field_cost/edit");
        let of_a = sorted(format!("s7_cost_{}", suffix()));
        // What the form, the list and the gather editor's warning say.
        let said = async || {
            let page = browser.page(&form).await;
            let told = page.contains("data-field-index");
            let marked = on(&a, async {
                trovato_kernel::gather::field_index::fields_used_by(
                    &app().state.gather().list_queries(),
                )
                .contains(&(kind.clone(), "field_cost".to_string()))
            })
            .await;
            let warned: Vec<String> = on(
                &a,
                trovato_kernel::gather::field_index::unindexed_fields(
                    &app().db,
                    app().state.content_types(),
                    app().state.gather(),
                    &of_a.definition,
                ),
            )
            .await
            .into_iter()
            .map(|f| f.reason)
            .collect();
            (
                page.contains("Off by default: no listing"),
                page.contains("On by default: a listing filters or sorts"),
                told,
                marked,
                warned,
            )
        };
        let before = said().await;
        assert_eq!(
            before,
            (true, false, false, false, vec!["not_marked".to_string()])
        );
        // What the field list says of the field's index.
        let listed = async || {
            let page = browser.page(&fields).await;
            let at = page.find("data-field-index=\"").expect("the field's index");
            page[at..].split('"').nth(1).unwrap().to_string()
        };
        assert_eq!(listed().await, "none");
        save(&b, sorted(format!("s7_cost_{}", suffix())))
            .await
            .expect("B's gather");
        assert_eq!(said().await, before, "A is told of B's gather");
        // The index B's listing needs is made, and is as little A's to know of.
        trovato_kernel::gather::field_index::reconcile(
            &app().db,
            app().state.content_types(),
            app().state.gather(),
        )
        .await
        .unwrap();
        let wanted: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item_field_index WHERE item_type = $1 AND field_name = 'field_cost'",
        )
        .bind(&kind)
        .fetch_one(&app().db)
        .await
        .unwrap();
        assert_eq!(wanted, 1, "the index B's listing needs");
        assert_eq!(said().await, before, "A is told of B's index");
        assert_eq!(listed().await, "none", "A's list tells of B's index");
        save(&a, of_a.clone()).await.expect("A's gather");
        let now = said().await;
        assert!(!now.0 && now.1 && now.2 && now.3, "A's own counts: {now:?}");
        assert_ne!(listed().await, "none");
    });
}

// ---------------------------------------------------------------------------
// Caches, routers and the other servers
// ---------------------------------------------------------------------------

/// A change made on one server is served by another, which builds that site's
/// routes again and no other's; a page kept for another site stays kept.
#[test]
fn a_change_reaches_the_other_servers_and_one_sites_caches_alone() {
    run_test(async {
        let _turn = SITE_PLUGINS.lock().await;
        let db = common::migrated_db::migrated_scratch_file_copy("bg57s7_two").await;
        let (first, second) = (site_app_on(db.url()).await, site_app_on(db.url()).await);
        let mut sites = Vec::new();
        for name in ["one", "two"] {
            let made = tenant_service::create_site_with_new_owner(
                &first.db,
                name,
                name,
                "owner",
                &format!("{name}@{BASE_DOMAIN}"),
                Some(BASE_DOMAIN),
                Some(NETWORK_HOST),
                None,
            )
            .await
            .unwrap();
            sites.push((made.tenant.id, made.primary_domain.unwrap()));
        }
        let (id, path) = ("s7_far".to_string(), "far".to_string());
        ship_to(
            &first.db,
            &listing(&id, "Shipped", "s7", Some(&path)),
            "core",
        )
        .await;
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission) \
             SELECT id, 'access content' FROM roles WHERE machine_name = 'anonymous' \
             ON CONFLICT DO NOTHING",
        )
        .execute(&first.db)
        .await
        .unwrap();
        for server in [&first, &second] {
            server
                .state
                .tenant_domains()
                .reload_from_db(&server.db)
                .await
                .unwrap();
            server.state.gather().reload_from_db().await.unwrap();
        }
        let save_on = async |site: Uuid, label: &str| {
            tenant_scope::scope(
                scope_of(site),
                first
                    .state
                    .gather()
                    .register_query(listing(&id, label, "s7", Some(&path))),
            )
            .await
            .expect("the site's change");
        };
        let heard = async |site: Uuid, label: &str| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                let now = tenant_scope::scope(scope_of(site), async {
                    second.state.gather().get_query(&id).map(|g| g.label)
                })
                .await;
                if now.as_deref() == Some(label) {
                    return;
                }
                assert!(
                    std::time::Instant::now() < deadline,
                    "the other server still has {now:?}, not {label}"
                );
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
        };
        let (one, two) = (sites[0].0, sites[1].0);
        for (site, _) in &sites {
            save_on(*site, "First").await;
            heard(*site, "First").await;
        }
        // With its language in the address: only then may a page be shared where a
        // site has several languages.
        let get = async |server: &TestApp, host: &str| {
            let response = server
                .request(
                    Request::get(format!("/it/{path}"))
                        .header(header::HOST, host)
                        .header("accept", "text/html")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await;
            let marker = response
                .headers()
                .get("x-trovato-page-cache")
                .map(|v| v.to_str().unwrap().to_string());
            let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
                .await
                .unwrap();
            (marker, String::from_utf8_lossy(&bytes).into_owned())
        };
        let drain = async || {
            trovato_kernel::edge_cache::drain_now(&first.state).await;
        };
        // The pages and what is purged are Redis's, which the tests beside this one
        // share: a purge of theirs of a tag both pages carry takes the other site's
        // page too, and the change is made again.
        let purged = async || -> Vec<Option<String>> {
            let mut redis = app()
                .state
                .redis()
                .get_multiplexed_async_connection()
                .await
                .unwrap();
            redis::cmd("HMGET")
                .arg(trovato_kernel::cache::page::TAGS_KEY)
                .arg(&["site", "items"])
                .query_async(&mut redis)
                .await
                .unwrap()
        };
        let mut kept = false;
        for round in 0..50 {
            let label = format!("Change {round}");
            drain().await;
            let others = purged().await;
            let mut stored = true;
            for (_, host) in &sites {
                get(&first, host).await;
                stored &= get(&first, host).await.0.as_deref() == Some("hit");
            }
            // The builds the changes before still owe are done once each server has
            // heard of both.
            let builds = second.state.live_route_builds().snapshot();
            save_on(one, &label).await;
            heard(one, &label).await;
            drain().await;
            // It builds just after it has read the change.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            let now = loop {
                let now = second.state.live_route_builds().snapshot();
                if now.site(one) > builds.site(one) || std::time::Instant::now() > deadline {
                    break now;
                }
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            };
            assert_eq!(now.full, builds.full, "every router was built again");
            assert!(now.site(one) > builds.site(one));
            assert_eq!(now.site(two), builds.site(two), "the other site's router");
            for server in [&first, &second] {
                let (_, body) = get(server, &sites[0].1).await;
                assert!(body.contains(&label), "{body}");
            }
            let (marker, body) = get(&first, &sites[1].1).await;
            assert!(body.contains("First"));
            kept = stored && marker.as_deref() == Some("hit");
            if kept || (stored && others == purged().await) {
                break;
            }
        }
        assert!(kept, "the other site's page went with every change");
        for server in [first, second] {
            server.db.close().await;
        }
    });
}

/// Reading the gathers again while a site is being removed leaves no redirect of a
/// gather's own address behind: the site is looked at once its removal is decided.
#[test]
fn a_removed_site_gets_no_redirect_of_its_gathers() {
    common::ensure_plugin_tables(app(), "trovato_redirects");
    run_test(async {
        let (site, id) = (Uuid::now_v7(), format!("s7_gone_{}", suffix()));
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(site)
            .bind(format!("s7gone-{}", suffix()))
            .execute(&app().db)
            .await
            .unwrap();
        sqlx::query(
            "INSERT INTO site_gather_query \
                 (tenant_id, query_id, label, definition, display, plugin, created, changed) \
             VALUES ($1, $2, 'Gone', $3, $4, 'admin', 1, 1)",
        )
        .bind(site)
        .bind(&id)
        .bind(json!({ "base_table": "item" }))
        .bind(json!({ "canonical_url": "/gone" }))
        .execute(&app().db)
        .await
        .unwrap();
        let mut removal = app().db.begin().await.unwrap();
        sqlx::query("DELETE FROM tenant WHERE id = $1")
            .bind(site)
            .execute(&mut *removal)
            .await
            .unwrap();
        // What a reading of a test beside this one wrote before, gone at once: a
        // redirect that is still to be seen is not written again.
        sqlx::query("DELETE FROM redirect WHERE tenant_id = $1")
            .bind(site)
            .execute(&app().db)
            .await
            .unwrap();
        let remover: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *removal)
            .await
            .unwrap();
        // The site is still there for whoever reads now.
        let reading = tokio::spawn(app().state.gather().reload_from_db());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let waiting: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                 WHERE datname = current_database() AND $1 = ANY (pg_blocking_pids(pid)))",
            )
            .bind(remover)
            .fetch_one(&app().db)
            .await
            .unwrap();
            if waiting || reading.is_finished() {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "the reading hangs");
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
        removal.commit().await.unwrap();
        reading.await.unwrap().unwrap();
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM redirect WHERE tenant_id = $1")
            .bind(site)
            .fetch_one(&app().db)
            .await
            .unwrap();
        assert_eq!(left, 0, "a site that is gone has a redirect");
    });
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

async fn export(site: &Site, dir: &Path) {
    let storage = DirectConfigStorage::new(app().db.clone());
    on(
        site,
        config_yaml::export_config(&storage, &app().db, dir, false),
    )
    .await
    .unwrap_or_else(|e| panic!("export {}: {e:#}", site.machine));
}

async fn import(site: &Site, dir: &Path) {
    let storage = DirectConfigStorage::new(app().db.clone());
    on(
        site,
        config_yaml::import_config(&storage, &app().db, dir, false),
    )
    .await
    .unwrap_or_else(|e| panic!("import into {}: {e:#}", site.machine));
    reload().await;
}

/// Of `site`'s whole export, the files whose name or text has `wanted` in it.
async fn files_of(site: &Site, wanted: &[&str]) -> tempfile::TempDir {
    let (whole, kept) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    export(site, whole.path()).await;
    for file in std::fs::read_dir(whole.path()).unwrap() {
        let file = file.unwrap().path();
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        let text = std::fs::read_to_string(&file).unwrap();
        if (name.starts_with("gather_query.") || name.starts_with("tile."))
            && wanted.iter().any(|w| name.contains(w) || text.contains(w))
        {
            std::fs::copy(&file, kept.path().join(&name)).unwrap();
        }
    }
    kept
}

/// Two sites with the same gather ids and the same tile names each export and
/// import their own, into themselves and into a site that has neither.
#[test]
fn config_carries_each_sites_own_gathers_and_tiles() {
    run_test(async {
        let (a, b, target) = (
            seed_site("s7ca").await,
            seed_site("s7cb").await,
            seed_site("s7cc").await,
        );
        let (shipped, own) = (
            format!("s7_cfg_{}", suffix()),
            format!("s7_cown_{}", suffix()),
        );
        let tile = format!("s7_ctile_{}", suffix());
        ship(&listing(&shipped, "Shipped", "s7", None), "core").await;
        for (site, word) in [(&a, "alder"), (&b, "beech")] {
            for id in [&shipped, &own] {
                save(site, listing(id, &format!("{word} {id}"), word, None))
                    .await
                    .unwrap();
            }
            common::tiles::put(
                &app().db,
                site.tenant,
                json!({
                    "machine_name": tile, "label": format!("Tile {word}"),
                    "tile_type": "gather_query", "config": { "query_id": own, "items": 3 },
                }),
            )
            .await;
        }
        let wanted = [shipped.as_str(), own.as_str(), tile.as_str()];
        let (of_a, of_b) = (files_of(&a, &wanted).await, files_of(&b, &wanted).await);
        for (dir, word) in [(&of_a, "alder"), (&of_b, "beech")] {
            let text =
                std::fs::read_to_string(dir.path().join(format!("gather_query.{shipped}.yml")))
                    .expect("the site's copy is exported");
            assert!(text.contains(word), "{text}");
            assert!(
                !text.contains("template") && !text.contains("tenant"),
                "{text}"
            );
        }
        // Each takes its own again, and a third site those of the first.
        import(&a, of_a.path()).await;
        import(&b, of_b.path()).await;
        import(&target, of_a.path()).await;
        for (site, word) in [(&a, "alder"), (&b, "beech"), (&target, "alder")] {
            for id in [&shipped, &own] {
                assert_eq!(
                    label(site, id).await,
                    Some(format!("{word} {id}")),
                    "{}",
                    site.machine
                );
            }
            let stored = common::tiles::own(&app().db, site.tenant, &tile)
                .await
                .expect("the site has the tile");
            assert_eq!(stored.label, format!("Tile {word}"), "{}", site.machine);
        }
        // A file that says what the site reads already makes no copy.
        let plain = seed_site("s7cd").await;
        let dir = tempfile::tempdir().unwrap();
        let gather = listing(&shipped, "Shipped", "s7", None);
        let mut file = serde_json::to_value(&gather).unwrap();
        file["plugin"] = json!("core");
        std::fs::write(
            dir.path().join(format!("gather_query.{shipped}.yml")),
            serde_yml::to_string(&file).unwrap(),
        )
        .unwrap();
        import(&plain, dir.path()).await;
        ship(&listing(&shipped, "Shipped", "newer", None), "core").await;
        let follows = on(&plain, async {
            let gather = app().state.gather().get_query(&shipped).unwrap();
            serde_json::to_string(&gather.definition).unwrap()
        })
        .await;
        assert!(
            follows.contains("newer"),
            "the import made a copy: {follows}"
        );
    });
}

/// `name` in the posted `fields` given `value`.
fn replaced(fields: &str, name: &str, value: &str) -> String {
    format!(
        "{}&{name}={}",
        without(fields, name),
        urlencoding::encode(value)
    )
}

/// The posted `fields` of the gather form, filled in with `gather`.
fn filled(fields: &str, gather: &GatherQuery) -> String {
    let mut fields = fields.to_string();
    for (name, value) in [
        ("query_id", gather.query_id.clone()),
        ("label", gather.label.clone()),
        (
            "definition_json",
            serde_json::to_string(&gather.definition).unwrap(),
        ),
        (
            "display_json",
            serde_json::to_string(&gather.display).unwrap(),
        ),
    ] {
        fields = replaced(&fields, name, &value);
    }
    fields
}

/// The posted `fields` without `name`.
fn without(fields: &str, name: &str) -> String {
    fields
        .split('&')
        .filter(|pair| pair.split('=').next() != Some(name))
        .collect::<Vec<_>>()
        .join("&")
}
