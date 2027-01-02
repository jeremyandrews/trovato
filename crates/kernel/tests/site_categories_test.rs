#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every site has its own categories (hosted tenancy part S8,
//! `docs/design/hosted-tenancy.md`, "What S8 built").
//!
//! A category is named by its site and its machine name: two sites each have
//! their own `topics`, a tag's slug is unique in its own site's category, and
//! what an owner renames or deletes is their own. The workflow stages are the
//! main site's until part S9, so no site changes its `stages`.
//!
//! The tests of running sites share one `host` mode app on a scratch database
//! of this file's own, because they change the main site's categories too; the
//! upgrades have a database each. Requires Postgres and Redis.

mod common;
#[path = "common/install.rs"]
// This file starts a server with no plugin of its own.
#[allow(dead_code)]
mod install;

use std::collections::BTreeMap;
use std::path::Path;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, extract_cookies, form_fields, run_test};
use install::Install;
use serde_json::{Value, json};
use sqlx::PgPool;
use tower::ServiceExt;
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml as config_yaml;
use trovato_kernel::content::comment_kind::NewComment;
use trovato_kernel::content::owned_vocabulary::{self, CreateOwned, CreateRefused};
use trovato_kernel::gather::GatherQuery;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{
    Category, CreateCategory, CreateItem, CreateTag, Tag, UpdateCategory, UpdateItem, UpdateTag,
    User,
};
use trovato_kernel::services::{site_templates, tenant_service};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use trovato_kernel::tools::{self, Channel, Mode, Principal};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg57s8-test.invalid";
const BASE_DOMAIN: &str = "bg57s8-test.invalid";
const PASSWORD: &str = "test-password-123";

/// The migration of this part, by its description.
const MIGRATION: &str = "incompatible_categories_per_site";

// ---------------------------------------------------------------------------
// The app, its sites, their categories and tags
// ---------------------------------------------------------------------------

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let db = before_the_upgrade("bg57s8_app").await;
                let url = db.url();
                upgrade_with_a_lost_tag(db.pool()).await;
                trovato_kernel::plugin::status::install_plugin(
                    db.pool(),
                    "trovato_categories",
                    "1.0.0",
                )
                .await
                .expect("enable the categories plugin, whose routes the API is");
                trovato_kernel::plugin::status::install_plugin(
                    db.pool(),
                    "test_owned_vocabulary",
                    "1.0.0",
                )
                .await
                .expect("enable the plugin whose clubs own categories");
                db.drop_at_exit();
                TestApp::with_rate_limits(move |config| {
                    config.database_url = url;
                    config.database_max_connections = 10;
                    config.plugins_dirs = vec![common::project_root().join("plugins")];
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                    config.site_url = format!("https://{NETWORK_HOST}");
                })
                .await
            })
        })
        .join()
        .expect("host mode test app init thread panicked")
    })
}

/// The category `HARBOUR_BOATS` of a club of the site `harbour`, and a tag of the
/// main site in it, which an import without `--site` could make before this part.
const HARBOUR_BOATS: &str = "harbour_boats";

/// Bring `pool`, a [`before_the_upgrade`] one, to this release as an upgrade does, with
/// a tag of the main site in a category that a club of another site owns.
async fn upgrade_with_a_lost_tag(pool: &PgPool) {
    let harbour = bare_site(pool, "harbour").await;
    let club = bare_item(pool, harbour, LIVE_STAGE_ID, "Harbour club", json!({})).await;
    bare_category(
        pool,
        harbour,
        HARBOUR_BOATS,
        "Harbour boats",
        Some(&club.to_string()),
    )
    .await;
    sqlx::query(
        "UPDATE category SET owner_type = 'club', description = 'Where the boats lie' \
         WHERE id = $1",
    )
    .bind(HARBOUR_BOATS)
    .execute(pool)
    .await
    .unwrap();
    bare_tag(
        pool,
        DEFAULT_TENANT_ID,
        HARBOUR_BOATS,
        "Lost oar",
        "lost-oar",
    )
    .await;
    trovato_kernel::db::run_migrations(pool)
        .await
        .expect("the upgrade");
}

/// Held by a test that stores a lens and by one that starts a second server. A process
/// holds the stored lenses once, as it has one server; the second, on a database of its
/// own, puts that database's in their place.
fn one_server_reads_lenses() -> std::sync::MutexGuard<'static, ()> {
    static ONE: std::sync::Mutex<()> = std::sync::Mutex::new(());
    ONE.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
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

impl Site {
    /// Run `work` on this site, as a request on its host runs.
    async fn on<F: std::future::Future>(&self, work: F) -> F::Output {
        tenant_scope::scope(scope_of(self.tenant), Box::pin(work)).await
    }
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
    Site {
        host,
        tenant: created.tenant.id,
        machine,
        owner: created.owner_id,
    }
}

fn category(id: &str, label: &str) -> CreateCategory {
    CreateCategory {
        id: id.to_string(),
        label: label.to_string(),
        description: None,
        hierarchy: Some(2),
        weight: Some(0),
    }
}

fn tag(category: &str, label: &str, slug: &str) -> CreateTag {
    CreateTag {
        category_id: category.to_string(),
        label: label.to_string(),
        description: None,
        slug: Some(slug.to_string()),
        weight: Some(0),
        parent_ids: None,
    }
}

/// A category `id` of `site`'s own, as its screens make one.
async fn make_category(site: &Site, id: &str, label: &str) {
    site.on(app()
        .state
        .categories()
        .create_category(category(id, label)))
        .await
        .unwrap_or_else(|e| panic!("{} makes {id}: {e:#}", site.machine));
}

async fn make_tag(site: &Site, of: &str, label: &str, slug: &str) -> Uuid {
    site.on(app().state.categories().create_tag(tag(of, label, slug)))
        .await
        .unwrap_or_else(|e| panic!("{} tags {of} with {slug}: {e:#}", site.machine))
        .id
}

fn relabel(label: &str) -> UpdateCategory {
    UpdateCategory {
        label: Some(label.to_string()),
        description: None,
        hierarchy: None,
        weight: None,
    }
}

/// The label `site` reads for `id`, from the cache, which the database's
/// answer must equal.
async fn label_on(site: &Site, id: &str) -> Option<String> {
    site.on(async {
        let cached = app().state.categories().get_category(id).await.unwrap();
        let stored = Category::find_by_id(&app().db, id).await.unwrap();
        let of = |c: Option<Category>| c.map(|c| c.label);
        let (cached, stored) = (of(cached), of(stored));
        assert_eq!(cached, stored, "{}'s cache of {id}", site.machine);
        cached
    })
    .await
}

/// The labels `site` lists as the tags of `id`.
async fn tags_on(site: &Site, id: &str) -> Vec<String> {
    site.on(async {
        let cached = app().state.categories().list_tags(id).await.unwrap();
        let stored = Tag::list_by_category(&app().db, id).await.unwrap();
        let of = |tags: Vec<Tag>| tags.into_iter().map(|t| t.label).collect::<Vec<_>>();
        let (cached, stored) = (of(cached), of(stored));
        assert_eq!(cached, stored, "{}'s cached tags of {id}", site.machine);
        cached
    })
    .await
}

/// The ids of the categories `site` lists.
async fn listed_on(site: &Site) -> Vec<String> {
    let mut ids: Vec<String> = site
        .on(app().state.categories().list_categories())
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.id)
        .collect();
    ids.sort();
    ids
}

/// The rows of the category `id`, with their sites' machine names.
async fn rows_of(pool: &PgPool, id: &str) -> Vec<(String, String)> {
    sqlx::query_as(
        "SELECT t.machine_name::text, c.label::text FROM category c \
         JOIN tenant t ON t.id = c.tenant_id WHERE c.id = $1 ORDER BY 1",
    )
    .bind(id)
    .fetch_all(pool)
    .await
    .unwrap()
}

/// How many tag items `tenant` holds in `id`.
async fn count_tags(pool: &PgPool, tenant: Uuid, id: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM item WHERE kind = 2 AND tenant_id = $1 AND category_id = $2",
    )
    .bind(tenant)
    .bind(id)
    .fetch_one(pool)
    .await
    .unwrap()
}

/// The content type of the tests' items: a title, a term as a reference and as a
/// category field, and a note.
async fn story_type() -> &'static str {
    static MADE: tokio::sync::OnceCell<()> = tokio::sync::OnceCell::const_new();
    MADE.get_or_init(|| async {
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings, kind) \
             VALUES ('s8_story', 'Story', 'A story', true, 'Title', 'trovato_probe', $1, 'content') \
             ON CONFLICT (type) DO UPDATE SET settings = EXCLUDED.settings",
        )
        .bind(json!({ "fields": [{
            "field_name": "field_topic", "field_type": { "RecordReference": "category_term" },
            "label": "Topic", "required": false, "cardinality": 1, "settings": {},
            "personal_data": false,
        }, {
            "field_name": "field_kinds", "field_type": { "CategoryReference": "tags" },
            "label": "Kinds", "required": false, "cardinality": 1, "settings": {},
            "personal_data": false,
        }, {
            "field_name": "field_note", "field_type": { "Text": { "max_length": null } },
            "label": "Note", "required": false, "cardinality": 1, "settings": {},
            "personal_data": false,
        }] }))
        .execute(&app().db)
        .await
        .expect("seed a type");
        app().state.content_types().reload_from_db().await.unwrap();
    })
    .await;
    "s8_story"
}

async fn make_story(site: &Site, title: &str, topic: Uuid) -> Uuid {
    let input = CreateItem {
        item_type: story_type().await.to_string(),
        title: title.to_string(),
        author_id: site.owner,
        status: Some(1),
        promote: None,
        sticky: None,
        fields: Some(json!({ "field_topic": topic })),
        stage_id: Some(LIVE_STAGE_ID),
        language: Some("en".to_string()),
        log: None,
    };
    site.on(app().state.items().create(input, &admin()))
        .await
        .unwrap_or_else(|e| panic!("{} writes {title}: {e:#}", site.machine))
        .id
}

/// A shared gather whose route `/{prefix}/{slug}` lists the stories of a term
/// of `category`, with a feed.
async fn tag_page_gather(prefix: &str, category: &str) -> GatherQuery {
    let query: GatherQuery = serde_json::from_value(json!({
        "query_id": format!("s8_{prefix}"),
        "label": "By topic",
        "definition": {
            "base_table": "item",
            "item_type": story_type().await,
            "filters": [{ "field": "fields.field_topic", "operator": "equals",
                          "value": { "url_arg": "tag" } }],
            "sorts": [{ "field": "title", "direction": "asc", "nulls": null }]
        },
        "display": {
            "format": "list", "items_per_page": 10,
            "routes": [{
                "path": format!("/{prefix}/{{slug}}"),
                "params": [{ "segment": "slug", "param": "tag", "tag_category": category }]
            }]
        },
        "plugin": "core"
    }))
    .expect("the gather");
    main_site()
        .on(app().state.gather().register_query(query.clone()))
        .await
        .expect("register the gather");
    sqlx::query("UPDATE gather_query SET tenant_id = NULL WHERE query_id = $1")
        .bind(&query.query_id)
        .execute(&app().db)
        .await
        .unwrap();
    app().state.gather().refresh_local().await.unwrap();
    query
}

/// GET `path` on `site` through the display routes `main` builds at startup.
async fn get_route(site: &Site, query: &GatherQuery, path: &str) -> (StatusCode, String) {
    let router = trovato_kernel::routes::gather_routes::build_gather_route_router(
        std::slice::from_ref(query),
    );
    serve(site, router, path).await
}

/// GET `path` on `site` through `router`, which `main` builds at startup.
async fn serve(
    site: &Site,
    router: axum::Router<trovato_kernel::state::AppState>,
    path: &str,
) -> (StatusCode, String) {
    let session_layer = trovato_kernel::session::create_session_layer(
        &trovato_test_utils::env::redis_url(),
        tower_sessions::cookie::SameSite::Strict,
        trovato_kernel::session::CookieSecure::Always,
    )
    .await
    .expect("create session layer");
    let router = router
        .with_state(app().state.clone())
        .layer(axum::Extension(
            trovato_kernel::middleware::language::ResolvedLanguage("en".to_string()),
        ))
        .layer(session_layer);
    site.on(async {
        let response = router
            .oneshot(Request::get(path).body(Body::empty()).unwrap())
            .await
            .expect("serve");
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    })
    .await
}

/// What the tool `name` answers `site`'s owner.
async fn tool(site: &Site, name: &str, input: Value) -> Result<Value, String> {
    site.on(tools::invoke(
        &app().state,
        &Principal::session(site.owner),
        Channel::Form,
        name,
        input,
        Mode::Execute,
    ))
    .await
    .map(|answer| answer.into_value())
    .map_err(|e| format!("{e:?}"))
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
            let name = format!("bg57s8_admin_{}", suffix());
            app()
                .create_test_admin(&name, PASSWORD, &format!("{name}@example.com"))
                .await;
            name
        } else {
            User::update_password(&app().db, site.owner, PASSWORD)
                .await
                .expect("set the owner's password");
            "owner".to_string()
        };
        Self::signed_in(site, &name).await
    }

    /// A visitor of `site`.
    fn anonymous(site: &Site) -> Self {
        Self {
            host: site.host.clone(),
            ip: common::test_ip_for(&Uuid::now_v7().to_string()),
            cookies: String::new(),
        }
    }

    /// The account `name` signed in on `site`.
    async fn signed_in(site: &Site, name: &str) -> Self {
        let mut browser = Self::anonymous(site);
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

    async fn json(&self, path: &str) -> Value {
        serde_json::from_str(&self.page(path).await)
            .unwrap_or_else(|e| panic!("{} {path}: {e}", self.host))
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
// One machine name, a category on each site
// ---------------------------------------------------------------------------

/// Two sites and the main site each have a category of one machine name with a
/// tag of one slug: every screen, form, page, listing, answer of the API and
/// tool of a site shows its own.
#[test]
fn each_site_shows_its_own_category_of_one_name() {
    run_test(async {
        let (a, b) = (seed_site("s8a").await, seed_site("s8b").await);
        let network = main_site();
        let id = format!("genre_{}", suffix());
        let sites = [(&a, "Alpha"), (&b, "Beta"), (&network, "Mainly")];
        let prefix = format!("s8-genre-{}", suffix());
        let query = tag_page_gather(&prefix, &id).await;
        let mut terms = BTreeMap::new();
        for (site, name) in &sites {
            // Made by hand on the owner's screens.
            let browser = Browser::owner_of(site).await;
            let (status, body) = browser
                .submit(
                    "/admin/structure/categories/add",
                    "category_form",
                    &format!("label={name}+genres&id={id}&hierarchy=2"),
                )
                .await;
            assert_eq!(status, StatusCode::SEE_OTHER, "{name}: {body}");
            let (status, body) = browser
                .submit(
                    &format!("/admin/structure/categories/{id}/tags/add"),
                    "category_tag_form",
                    &format!("label={name}+jazz&slug=jazz"),
                )
                .await;
            assert_eq!(status, StatusCode::SEE_OTHER, "{name}: {body}");
            let term = site
                .on(Tag::find_by_slug(&app().db, &id, "jazz"))
                .await
                .unwrap()
                .expect("the tag by its slug");
            assert_eq!(term.label, format!("{name} jazz"));
            make_story(site, &format!("{name} story"), term.id).await;
            terms.insert(site.tenant, term.id);
        }

        let only = |place: &str, name: &str, text: &str| {
            for (_, other) in &sites {
                assert_eq!(
                    text.contains(&format!("{other} jazz"))
                        || text.contains(&format!("{other} genres"))
                        || text.contains(&format!("{other} story")),
                    *other == name,
                    "{other} on {name}'s {place}: {text}"
                );
            }
        };
        for (site, name) in &sites {
            assert_eq!(
                label_on(site, &id).await,
                Some(format!("{name} genres")),
                "{name}"
            );
            assert_eq!(tags_on(site, &id).await, [format!("{name} jazz")]);
            let browser = Browser::owner_of(site).await;
            let list = browser.page("/admin/structure/categories").await;
            only("category list", name, &list);
            assert_eq!(list.matches(&format!("{name} genres")).count(), 1);
            let terms_page = format!("/admin/structure/categories/{id}/tags");
            only("tag list", name, &browser.page(&terms_page).await);
            let edit = format!("/admin/structure/categories/{id}/edit");
            only("edit form", name, &browser.page(&edit).await);
            for path in [
                format!("/api/v1/category/{id}/tags"),
                format!("/api/v1/category/{id}/roots"),
                format!("/api/v1/tags/autocomplete?category={id}&q={name}"),
            ] {
                let answer = browser.json(&path).await.to_string();
                only(&path, name, &answer);
            }
            let listed = browser.json("/api/v1/categories").await.to_string();
            only("API list", name, &listed);

            let (status, page) = get_route(site, &query, &format!("/{prefix}/jazz")).await;
            assert_eq!(status, StatusCode::OK, "{name}: {page}");
            only("tag page", name, &page);

            // The tools, which MCP and the assistant call too.
            if site.tenant != DEFAULT_TENANT_ID {
                let listed = tool(site, "category_list", json!({})).await.unwrap();
                only("category_list", name, &listed.to_string());
                let tags = tool(site, "category_list_tags", json!({ "category_id": id }))
                    .await
                    .unwrap();
                only("category_list_tags", name, &tags.to_string());
            }

            // Another site's tag is not there.
            for (tenant, term) in &terms {
                let found = site.on(Tag::find_by_id(&app().db, *term)).await.unwrap();
                assert_eq!(found.is_some(), *tenant == site.tenant, "{name}");
            }
        }

        // A category the site has not is not there, whoever has one.
        let third = seed_site("s8c").await;
        assert_eq!(label_on(&third, &id).await, None);
        let browser = Browser::owner_of(&third).await;
        for path in [
            format!("/admin/structure/categories/{id}/tags"),
            format!("/admin/structure/categories/{id}/edit"),
            format!("/api/v1/category/{id}"),
        ] {
            assert_eq!(
                browser.get(&path).await.0,
                StatusCode::NOT_FOUND,
                "{path} on a site without it"
            );
        }
        let refused = third
            .on(app()
                .state
                .categories()
                .create_tag(tag(&id, "Folk", "folk")))
            .await;
        assert!(refused.is_err(), "a tag in no category of the site");
        let (status, _) = get_route(&third, &query, &format!("/{prefix}/jazz")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    });
}

/// A slug is unique in the site's own category: the same slug on two sites, and
/// not twice on one.
#[test]
fn a_slug_is_unique_in_its_own_sites_category() {
    run_test(async {
        let (a, b) = (seed_site("s8sa").await, seed_site("s8sb").await);
        make_tag(&a, "tags", "Sea of A", "sea").await;
        make_tag(&b, "tags", "Sea of B", "sea").await;
        let twice = a
            .on(app()
                .state
                .categories()
                .create_tag(tag("tags", "Sea again", "sea")))
            .await
            .expect_err("a second tag of the slug");
        assert!(twice.to_string().contains("another tag"), "{twice:#}");
        // Chosen from the label, each site's is its own.
        for site in [&a, &b] {
            let mut input = tag("tags", "Wide Sea", "");
            input.slug = None;
            let made = site
                .on(app().state.categories().create_tag(input))
                .await
                .unwrap();
            assert_eq!(made.slug.as_deref(), Some("wide-sea"), "{}", site.machine);
        }
    });
}

// ---------------------------------------------------------------------------
// What an owner changes is the site's own
// ---------------------------------------------------------------------------

/// The owner renames, reorders and deletes `topics` on their own site: the main
/// site and another site keep theirs, with their tags. `stages` is refused.
#[test]
fn an_owner_changes_their_own_topics_and_never_the_stages() {
    run_test(async {
        let (a, b) = (seed_site("s8oa").await, seed_site("s8ob").await);
        let network = main_site();
        let mark = suffix();
        for (site, name) in [(&a, "a"), (&b, "b"), (&network, "main")] {
            make_tag(
                site,
                "topics",
                &format!("Topic {name} {mark}"),
                &format!("s8-{mark}"),
            )
            .await;
            // Warm every site's cache.
            label_on(site, "topics").await;
            tags_on(site, "topics").await;
        }
        let before = (
            label_on(&b, "topics").await,
            tags_on(&b, "topics").await,
            label_on(&network, "topics").await,
            tags_on(&network, "topics").await,
        );

        let browser = Browser::owner_of(&a).await;
        let edit = "/admin/structure/categories/topics/edit";
        let (status, body) = browser
            .submit(edit, "category_form", "label=Ports+of+call&weight=-5")
            .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(
            label_on(&a, "topics").await.as_deref(),
            Some("Ports of call")
        );
        let weight = a
            .on(Category::find_by_id(&app().db, "topics"))
            .await
            .unwrap()
            .unwrap()
            .weight;
        assert_eq!(weight, -5, "reordered");
        let own = a
            .on(app().state.categories().list_categories())
            .await
            .unwrap()
            .into_iter()
            .filter(|c| c.id != "stages")
            .map(|c| c.id)
            .collect::<Vec<_>>();
        assert_eq!(own, ["topics", "tags"], "in the owner's order");
        let after = |site| async move {
            (
                label_on(site, "topics").await,
                tags_on(site, "topics").await,
            )
        };
        assert_eq!(after(&b).await, (before.0.clone(), before.1.clone()));
        assert_eq!(after(&network).await, (before.2.clone(), before.3.clone()));

        let (status, body) = browser
            .submit(
                "/admin/structure/categories/topics/delete",
                "category_delete_form",
                "",
            )
            .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(label_on(&a, "topics").await, None);
        assert_eq!(count_tags(&app().db, a.tenant, "topics").await, 0);
        assert_eq!(after(&b).await, (before.0, before.1));
        assert_eq!(after(&network).await, (before.2, before.3));
        // The owner may have it back, empty.
        make_category(&a, "topics", "Topics once more").await;
        assert!(tags_on(&a, "topics").await.is_empty());

        // The stages are the main site's.
        for (path, form, fields) in [
            (
                "/admin/structure/categories/stages/edit",
                "category_form",
                "label=Mine",
            ),
            (
                "/admin/structure/categories/stages/delete",
                "category_delete_form",
                "",
            ),
        ] {
            let (status, page) = browser.get(path).await;
            let answer = if status == StatusCode::OK {
                browser.submit(path, form, fields).await
            } else {
                (status, page)
            };
            assert_eq!(answer.0, StatusCode::FORBIDDEN, "{path}: {}", answer.1);
            assert!(
                answer.1.contains("the workflow stages"),
                "{path} says why: {}",
                answer.1
            );
        }
        let renamed = a
            .on(app()
                .state
                .categories()
                .update_category("stages", relabel("Mine")))
            .await;
        assert!(renamed.is_err(), "the service refuses it: {renamed:?}");
        let deleted = a
            .on(app().state.categories().delete_category("stages"))
            .await;
        assert!(deleted.is_err(), "the service refuses it: {deleted:?}");
        assert_eq!(
            label_on(&a, "stages").await,
            label_on(&network, "stages").await
        );
        // Each site's hold its own stages and no other site's.
        let of_main = tags_on(&network, "stages").await;
        assert!(!of_main.is_empty());
        assert!(tags_on(&a, "stages").await.is_empty(), "it made none");
        let own = a.on(common::create_test_stage(app(), "s9cat")).await;
        let label: String =
            sqlx::query_scalar("SELECT label::text FROM category_tag WHERE id = $1")
                .bind(own)
                .fetch_one(&app().db)
                .await
                .unwrap();
        assert_eq!(
            tags_on(&a, "stages").await.as_slice(),
            std::slice::from_ref(&label)
        );
        assert!(!tags_on(&network, "stages").await.contains(&label));
    });
}

/// What the main site changes in its own category reaches no other site.
#[test]
fn a_change_on_the_main_site_reaches_no_other() {
    run_test(async {
        let network = main_site();
        let id = format!("season_{}", suffix());
        make_category(&network, &id, "Season").await;
        let site = seed_site("s8m").await;
        site_templates::adopt(&app().db, &site.machine, "category", &id, false)
            .await
            .expect("adopt it");
        make_tag(&site, &id, "Spring", "spring").await;
        assert_eq!(label_on(&site, &id).await.as_deref(), Some("Season"));
        network
            .on(app()
                .state
                .categories()
                .update_category(&id, relabel("Time of year")))
            .await
            .unwrap();
        assert_eq!(label_on(&site, &id).await.as_deref(), Some("Season"));
        network
            .on(app().state.categories().delete_category(&id))
            .await
            .unwrap();
        assert_eq!(label_on(&network, &id).await, None);
        assert_eq!(label_on(&site, &id).await.as_deref(), Some("Season"));
        assert_eq!(tags_on(&site, &id).await, ["Spring"]);
    });
}

/// Outside a request a category id is the main site's, for a read and for a
/// change alike: a command answers one category, never one for each site.
#[test]
fn outside_a_request_a_category_is_the_main_sites() {
    run_test(async {
        let network = main_site();
        let site = seed_site("s8out").await;
        let (id, only_there) = (format!("shelf_{}", suffix()), format!("attic_{}", suffix()));
        make_category(&network, &id, "Main shelf").await;
        make_category(&site, &id, "Site shelf").await;
        make_category(&site, &only_there, "Attic").await;
        make_tag(&network, &id, "Main book", "book").await;
        let theirs = make_tag(&site, &id, "Site book", "book").await;

        let pool = &app().db;
        let listed = Category::list(pool).await.unwrap();
        assert_eq!(listed.iter().filter(|c| c.id == id).count(), 1);
        assert!(listed.iter().all(|c| c.id != only_there));
        assert_eq!(listed.iter().filter(|c| c.id == "topics").count(), 1);
        assert_eq!(
            Category::find_by_id(pool, &id)
                .await
                .unwrap()
                .unwrap()
                .label,
            "Main shelf"
        );
        assert!(!Category::exists(pool, &only_there).await.unwrap());
        let tags = Tag::list_by_category(pool, &id).await.unwrap();
        assert_eq!(tags.len(), 1, "{tags:?}");
        assert_eq!(tags[0].label, "Main book");
        assert_eq!(
            Tag::find_by_slug(pool, &id, "book")
                .await
                .unwrap()
                .unwrap()
                .label,
            "Main book"
        );
        assert_eq!(Tag::count_by_category(pool, &id).await.unwrap(), 1);
        assert_eq!(Tag::list_with_depth(pool, &id).await.unwrap().len(), 1);

        Category::update(pool, &id, relabel("Main shelf 2"))
            .await
            .unwrap();
        assert_eq!(label_on(&site, &id).await.as_deref(), Some("Site shelf"));
        // A tag of the site found by its id is still changed as its own.
        Tag::update(
            pool,
            theirs,
            UpdateTag {
                label: Some("Site book 2".to_string()),
                description: None,
                slug: None,
                weight: None,
            },
        )
        .await
        .unwrap()
        .expect("the site's tag");
        app().state.clear_local_caches().await;
        assert_eq!(tags_on(&site, &id).await, ["Site book 2"]);
        assert!(Category::delete(pool, &id).await.unwrap());
        app().state.clear_local_caches().await;
        assert_eq!(label_on(&site, &id).await.as_deref(), Some("Site shelf"));
        assert_eq!(tags_on(&site, &id).await, ["Site book 2"]);
    });
}

/// A site's deletion takes its categories and nobody else's; one that still has
/// tags is not deleted, as one that has items is not.
#[test]
fn a_sites_deletion_takes_its_own_categories() {
    run_test(async {
        let (a, b) = (seed_site("s8da").await, seed_site("s8db").await);
        let id = format!("reef_{}", suffix());
        for site in [&a, &b, &main_site()] {
            make_category(site, &id, &site.machine).await;
            make_tag(site, &id, "Wreck", "wreck").await;
        }
        let pool = app().db.clone();
        let delete = async || {
            for sql in [
                "DELETE FROM user_tenant_role WHERE tenant_id = $1",
                "DELETE FROM user_tenant WHERE tenant_id = $1",
                "DELETE FROM users WHERE tenant_id = $1",
                "DELETE FROM item WHERE tenant_id = $1 AND kind = 7",
                "DELETE FROM site_config WHERE tenant_id = $1",
                "DELETE FROM roles WHERE tenant_id = $1",
            ] {
                sqlx::query(sql)
                    .bind(a.tenant)
                    .execute(&pool)
                    .await
                    .unwrap_or_else(|e| panic!("{sql}: {e}"));
            }
            sqlx::query("DELETE FROM tenant WHERE id = $1")
                .bind(a.tenant)
                .execute(&pool)
                .await
        };
        let refused = delete().await;
        assert!(refused.is_err(), "a site with a tag was deleted");
        assert_eq!(count_tags(&pool, a.tenant, &id).await, 1);
        sqlx::query("DELETE FROM item WHERE tenant_id = $1")
            .bind(a.tenant)
            .execute(&pool)
            .await
            .unwrap();
        delete().await.expect("a site with no item is deleted");
        let left: Vec<String> = rows_of(&pool, &id).await.into_iter().map(|r| r.0).collect();
        let mut expected = vec!["default".to_string(), b.machine.clone()];
        expected.sort();
        assert_eq!(left, expected);
        assert_eq!(count_tags(&pool, b.tenant, &id).await, 1);
        assert_eq!(count_tags(&pool, DEFAULT_TENANT_ID, &id).await, 1);
    });
}

// ---------------------------------------------------------------------------
// A new site, and one more category
// ---------------------------------------------------------------------------

/// A new site has its own `tags`, `topics` and `stages`, copied from the main
/// site's as they are then, with none of its tags; and no other category.
#[test]
fn a_new_site_has_its_own_three_categories_and_no_tag() {
    run_test(async {
        let network = main_site();
        let extra = format!("extra_{}", suffix());
        make_category(&network, &extra, "Extra").await;
        make_tag(
            &network,
            "tags",
            "On the main site",
            &format!("m-{}", suffix()),
        )
        .await;
        let site = seed_site("s8new").await;
        assert_eq!(listed_on(&site).await, ["stages", "tags", "topics"]);
        let rows: Vec<Value> = sqlx::query_scalar(
            "SELECT to_jsonb(c) - 'tenant_id' FROM category c \
             WHERE tenant_id = $1 AND id IN ('stages', 'tags', 'topics') ORDER BY id",
        )
        .bind(site.tenant)
        .fetch_all(&app().db)
        .await
        .unwrap();
        let of_main: Vec<Value> = sqlx::query_scalar(
            "SELECT to_jsonb(c) - 'tenant_id' FROM category c \
             WHERE tenant_id = $1 AND id IN ('stages', 'tags', 'topics') ORDER BY id",
        )
        .bind(DEFAULT_TENANT_ID)
        .fetch_all(&app().db)
        .await
        .unwrap();
        assert_eq!(rows, of_main);
        for id in ["tags", "topics"] {
            assert!(tags_on(&site, id).await.is_empty(), "{id}");
        }
        assert_eq!(label_on(&site, &extra).await, None);
    });
}

/// What `trovato site adopt-template <site> category <id>` prints.
async fn adopt_by_command(site: &Site, id: &str) -> String {
    let work = tempfile::tempdir().expect("a work directory");
    let root = common::project_root();
    let url = app()
        .db
        .connect_options()
        .get_database()
        .map(|name| {
            let server = trovato_test_utils::env::database_url();
            let (server, _) = server.rsplit_once('/').expect("a database URL");
            format!("{server}/{name}")
        })
        .expect("the app's database");
    let out = tokio::process::Command::new(env!("CARGO_BIN_EXE_trovato"))
        .env_clear()
        .current_dir(work.path())
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("DATABASE_URL", url)
        .env("REDIS_URL", trovato_test_utils::env::redis_url())
        .env("DATABASE_MAX_CONNECTIONS", "3")
        .env("RUST_LOG", "warn")
        .env("TEMPLATES_DIR", root.join("templates"))
        .env("STATIC_DIR", root.join("static"))
        .env("UPLOADS_DIR", work.path().join("uploads"))
        .env("THEMES_DIR", work.path().join("themes"))
        .env("PLUGINS_DIR", work.path().join("plugins"))
        .args(["site", "adopt-template", &site.machine, "category", id])
        .stdin(std::process::Stdio::null())
        .output()
        .await
        .expect("run trovato");
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{said}");
    said
}

/// `trovato site adopt-template <site> category <id>`: a copy with no tags, once;
/// `--replace` takes the main site's definition again and keeps the tags.
#[test]
fn a_site_adopts_another_category_of_the_main_site() {
    run_test(async {
        let network = main_site();
        let id = format!("cuisine_{}", suffix());
        network
            .on(app().state.categories().create_category(CreateCategory {
                id: id.clone(),
                label: "Cuisine".to_string(),
                description: Some("Where a dish is from".to_string()),
                hierarchy: Some(1),
                weight: Some(4),
            }))
            .await
            .unwrap();
        make_tag(&network, &id, "Thai", "thai").await;
        let site = seed_site("s8ad").await;
        let adopt = |id: String, replace: bool| {
            let machine = site.machine.clone();
            async move { site_templates::adopt(&app().db, &machine, "category", &id, replace).await }
        };
        let done = adopt(id.clone(), false).await.expect("adopt it");
        assert!(
            matches!(done, site_templates::Adopted::Copied { .. }),
            "{done:?}"
        );
        let copy = site
            .on(Category::find_by_id(&app().db, &id))
            .await
            .unwrap()
            .expect("the copy");
        assert_eq!(
            (
                copy.label.as_str(),
                copy.description.as_deref(),
                copy.hierarchy,
                copy.weight
            ),
            ("Cuisine", Some("Where a dish is from"), 1, 4)
        );
        assert!(tags_on(&site, &id).await.is_empty(), "a tag came along");
        make_tag(&site, &id, "Ligurian", "ligurian").await;
        site.on(app()
            .state
            .categories()
            .update_category(&id, relabel("Kitchens")))
            .await
            .unwrap();
        assert_eq!(
            adopt(id.clone(), false).await.unwrap(),
            site_templates::Adopted::Unchanged
        );
        assert_eq!(label_on(&site, &id).await.as_deref(), Some("Kitchens"));
        let done = adopt(id.clone(), true).await.unwrap();
        assert!(
            matches!(done, site_templates::Adopted::Replaced { .. }),
            "{done:?}"
        );
        app().state.clear_local_caches().await;
        assert_eq!(label_on(&site, &id).await.as_deref(), Some("Cuisine"));
        assert_eq!(tags_on(&site, &id).await, ["Ligurian"]);
        assert_eq!(tags_on(&network, &id).await, ["Thai"]);

        let missing = adopt(format!("none_{}", suffix()), false).await;
        assert!(
            missing.unwrap_err().to_string().contains("no category"),
            "it names what is missing"
        );
        let stages = adopt("stages".to_string(), true).await;
        assert!(stages.is_err(), "the stages are not replaced: {stages:?}");
        let said = adopt_by_command(&site, "stages").await;
        assert!(said.contains("already has its own"), "{said}");
        assert!(
            !said.contains("--replace"),
            "it suggests what is refused: {said}"
        );
        assert!(said.contains("the workflow stages"), "it says why: {said}");
        let said = adopt_by_command(&site, &id).await;
        assert!(said.contains("With --replace"), "{said}");
        let into_main = site_templates::adopt(&app().db, "default", "category", &id, false).await;
        assert!(into_main.is_err(), "the main site has nothing to copy");
    });
}

// ---------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------

async fn export(site: &Site, dir: &Path) {
    let storage = DirectConfigStorage::new(app().db.clone());
    site.on(config_yaml::export_config(&storage, &app().db, dir, false))
        .await
        .unwrap_or_else(|e| panic!("export {}: {e:#}", site.machine));
}

async fn import(site: &Site, dir: &Path, dry_run: bool) -> anyhow::Result<String> {
    let storage = DirectConfigStorage::new(app().db.clone());
    let done = site
        .on(config_yaml::import_config(
            &storage,
            &app().db,
            dir,
            dry_run,
        ))
        .await
        .map(|r| format!("{r:?}"))
        .map_err(|e| anyhow::anyhow!("{e:#}"));
    app().state.clear_local_caches().await;
    done
}

/// The category and tag files of `site`'s export.
async fn taxonomy_of(site: &Site) -> (tempfile::TempDir, BTreeMap<String, String>) {
    let whole = tempfile::tempdir().unwrap();
    export(site, whole.path()).await;
    let one = tempfile::tempdir().unwrap();
    let mut files = BTreeMap::new();
    for entry in std::fs::read_dir(whole.path()).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name.starts_with("category.") || name.starts_with("tag.") {
            std::fs::copy(&path, one.path().join(&name)).unwrap();
            files.insert(name, std::fs::read_to_string(&path).unwrap());
        }
    }
    (one, files)
}

/// Two sites export and import a category of one name with a tag of one slug,
/// each its own, and one site's set loads into another.
#[test]
fn config_carries_each_sites_own_categories() {
    run_test(async {
        let (a, b, target) = (
            seed_site("s8ca").await,
            seed_site("s8cb").await,
            seed_site("s8cc").await,
        );
        let id = format!("berth_{}", suffix());
        for (site, name) in [(&a, "A"), (&b, "B")] {
            make_category(site, &id, &format!("Berths of {name}")).await;
            make_tag(site, &id, &format!("North of {name}"), "north").await;
            make_tag(site, "tags", &format!("Calm of {name}"), "calm").await;
        }
        let ((dir_a, of_a), (dir_b, of_b)) = (taxonomy_of(&a).await, taxonomy_of(&b).await);
        let file = format!("category.{id}.yml");
        for (files, name) in [(&of_a, "A"), (&of_b, "B")] {
            assert!(files[&file].contains(&format!("Berths of {name}")));
            assert!(files.contains_key("category.tags.yml"), "{files:?}");
            let tags: Vec<&String> = files
                .iter()
                .filter(|(f, _)| f.starts_with("tag."))
                .map(|(_, t)| t)
                .collect();
            assert_eq!(tags.len(), 2, "{files:?}");
            assert!(tags.iter().all(|t| t.contains(&format!("of {name}"))));
        }

        // Into its own site again: nothing changes.
        import(&a, dir_a.path(), false).await.expect("A into A");
        assert_eq!(taxonomy_of(&a).await.1, of_a);
        // Into another, twice: that site's own, and nobody else's.
        for dry_run in [true, false, false] {
            import(&target, dir_b.path(), dry_run)
                .await
                .unwrap_or_else(|e| panic!("B into another, dry run {dry_run}: {e:#}"));
            if dry_run {
                assert_eq!(label_on(&target, &id).await, None, "a dry run wrote");
            }
        }
        assert_eq!(label_on(&target, &id).await.as_deref(), Some("Berths of B"));
        assert_eq!(tags_on(&target, &id).await, ["North of B"]);
        assert_eq!(tags_on(&target, "tags").await, ["Calm of B"]);
        assert_eq!(taxonomy_of(&a).await.1, of_a);
        assert_eq!(taxonomy_of(&b).await.1, of_b);
    });
}

/// A set whose tag takes the slug of another tag the site has is refused before
/// anything is written, by a dry run too, naming the file.
#[test]
fn a_slug_the_site_has_refuses_the_whole_import() {
    run_test(async {
        let (a, b) = (seed_site("s8ka").await, seed_site("s8kb").await);
        let id = format!("dock_{}", suffix());
        make_category(&a, &id, "Docks").await;
        make_tag(&a, &id, "Dry dock", "dry").await;
        make_tag(&a, "tags", "Calm", "calm").await;
        make_tag(&b, "tags", "Quiet", "calm").await;
        let (dir, files) = taxonomy_of(&a).await;
        let clash = files
            .iter()
            .find(|(_, text)| text.contains("Calm"))
            .map(|(name, _)| name.clone())
            .unwrap();
        for dry_run in [true, false] {
            let refused = import(&b, dir.path(), dry_run)
                .await
                .expect_err("a slug taken")
                .to_string();
            assert!(refused.contains(&clash), "it names the file: {refused}");
            assert!(refused.contains("calm"), "it names the slug: {refused}");
            assert!(!refused.contains("constraint"), "{refused}");
            assert_eq!(label_on(&b, &id).await, None, "something was written");
            assert_eq!(tags_on(&b, "tags").await, ["Quiet"]);
        }
        // Two tags of one set may not take one slug either.
        let twice = tempfile::tempdir().unwrap();
        for n in 0..2 {
            let id = Uuid::now_v7();
            std::fs::write(
                twice.path().join(format!("tag.{id}.yml")),
                json!({ "id": id, "category_id": "topics", "label": format!("Twin {n}"),
                        "description": null, "slug": "twin", "weight": 0,
                        "created": 1, "changed": 1 })
                .to_string(),
            )
            .unwrap();
        }
        assert!(import(&b, twice.path(), false).await.is_err());
        assert!(tags_on(&b, "topics").await.is_empty());
        // A slug that moves from one tag of the site to another in one set is no
        // clash.
        let (dir, _) = taxonomy_of(&b).await;
        import(&b, dir.path(), false).await.expect("its own set");
    });
}

/// A site's import never changes `stages`, and says nothing is wrong with a set
/// that holds it as it is.
#[test]
fn a_sites_import_leaves_the_stages_alone() {
    run_test(async {
        let site = seed_site("s8st").await;
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("category.stages.yml"),
            json!({ "id": "stages", "label": "Ours", "description": null,
                    "hierarchy": 0, "weight": 3 })
            .to_string(),
        )
        .unwrap();
        let answer = import(&site, dir.path(), false).await;
        assert!(
            format!("{answer:?}").contains("stages"),
            "it says what it left: {answer:?}"
        );
        assert_eq!(
            label_on(&site, "stages").await,
            label_on(&main_site(), "stages").await
        );
    });
}

// ---------------------------------------------------------------------------
// Feeds
// ---------------------------------------------------------------------------

/// A feed prints the labels of its own site's tags alone: not of another site's
/// tag whose id an item's text holds, nor of a category its reader may not see. Nor
/// does the full text, whose lens draws the tag field itself.
#[test]
fn a_feed_prints_no_other_sites_and_no_hidden_label() {
    let _one_server = one_server_reads_lenses();
    run_test(async {
        let (a, b) = (seed_site("s8fa").await, seed_site("s8fb").await);
        let m = suffix();
        let id = format!("feedcat_{m}");
        make_category(&a, &id, "Of A").await;
        make_category(&b, &id, "Of B").await;
        let ours = make_tag(&a, &id, &format!("Ours {m}"), "ours").await;
        let theirs = make_tag(&b, &id, &format!("Theirs {m}"), "theirs").await;
        let private = format!("private_{m}");
        a.on(owned_vocabulary::create(
            &app().db,
            CreateOwned {
                owner_type: "club".to_string(),
                owner_id: format!("club-{m}"),
                id: private.clone(),
                label: "Private".to_string(),
                description: None,
                hierarchy: None,
                weight: None,
            },
        ))
        .await
        .expect("an owned category");
        let hidden = make_tag(&a, &private, &format!("Hidden {m}"), "hidden").await;
        for (n, note) in [theirs, hidden].into_iter().enumerate() {
            let story = make_story(&a, &format!("Entry {n} {m}"), ours).await;
            sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
                .bind(story)
                .bind(json!({ "field_note": note }))
                .execute(&app().db)
                .await
                .unwrap();
        }
        // The same two in the two tag fields, which the site's `feed` lens draws in the full
        // text: a reference is read as an item, a category field as a term, each with its
        // own query and read rule. An entry with the site's own tag shows both drawn.
        let lens = serde_json::from_value(
            json!({ "fields": [{ "field": "field_note" }, { "field": "field_topic" },
                                { "field": "field_kinds" }] }),
        )
        .unwrap();
        let kind = story_type().await;
        a.on(async {
            let fields = app()
                .state
                .content_types()
                .get(kind)
                .expect("the type")
                .fields;
            trovato_kernel::display::store::save(&app().db, kind, "feed", &lens, &fields)
                .await
                .expect("the site's feed lens")
                .expect("a valid lens");
        })
        .await;
        for (n, tag) in [(2, theirs), (3, hidden), (4, ours)] {
            let story = make_story(&a, &format!("Entry {n} {m}"), ours).await;
            sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
                .bind(story)
                .bind(json!({ "field_note": format!("Summary {n}"),
                               "field_topic": tag, "field_kinds": tag }))
                .execute(&app().db)
                .await
                .unwrap();
        }
        let query: GatherQuery = serde_json::from_value(json!({
            "query_id": format!("s8_feed_{m}"),
            "label": "A feed",
            "definition": { "base_table": "item", "item_type": story_type().await,
                            "sorts": [{ "field": "title", "direction": "asc", "nulls": null }] },
            "display": { "format": "list", "items_per_page": 10,
                         "feed": { "path": format!("/s8feed{m}/feed.xml") } },
            "plugin": "core"
        }))
        .expect("the gather");
        a.on(app().state.gather().register_query(query.clone()))
            .await
            .expect("register the gather");
        let router = trovato_kernel::routes::feed::build_feed_router(std::slice::from_ref(&query));
        for path in ["feed.xml", "feed.atom"] {
            let (status, body) = serve(&a, router.clone(), &format!("/s8feed{m}/{path}")).await;
            assert_eq!(status, StatusCode::OK, "{path}: {body}");
            for n in 0..5 {
                assert!(body.contains(&format!("Entry {n} {m}")), "{path}: {body}");
            }
            let full_text: Vec<&str> = if path == "feed.xml" {
                body.split("<content:encoded>").skip(1).collect()
            } else {
                body.split("<content ").skip(1).collect()
            };
            let full_text: Vec<&str> = full_text
                .iter()
                .map(|t| t.split("</content").next().unwrap())
                .collect();
            assert!(
                full_text
                    .iter()
                    .any(|t| t.matches(&format!("Ours {m}")).count() == 2),
                "{path}: the full text draws both tag fields: {body}"
            );
            for not_ours in ["Theirs", "Hidden", "Private", "Of B"] {
                let name = match not_ours {
                    "Theirs" | "Hidden" => format!("{not_ours} {m}"),
                    category => format!(">{category}<"),
                };
                assert!(!body.contains(&name), "{path} prints {not_ours}: {body}");
            }
            for address in ["/theirs", "/hidden", &private] {
                assert!(!body.contains(address), "{path} links {address}: {body}");
            }
        }
    });
}

// ---------------------------------------------------------------------------
// A set from before every site had its own categories
// ---------------------------------------------------------------------------

/// `trovato config import <dir>`, which runs in no site's scope.
async fn import_without_a_site(dir: &Path, dry_run: bool) -> anyhow::Result<String> {
    let storage = DirectConfigStorage::new(app().db.clone());
    let done = config_yaml::import_config(&storage, &app().db, dir, dry_run)
        .await
        .map(|r| format!("{r:?}"))
        .map_err(|e| anyhow::anyhow!("{e:#}"));
    app().state.clear_local_caches().await;
    done
}

/// The one warning of `answer`, an import's, about the tags of `site`.
fn about_tags_of(answer: &str, site: &Site) -> String {
    let said: Vec<&str> = answer
        .split("\", \"")
        .filter(|w| w.contains(&site.machine) && w.contains("tag"))
        .collect();
    assert_eq!(
        said.len(),
        1,
        "one warning about {}: {answer}",
        site.machine
    );
    said[0].to_string()
}

/// A set exported for the whole network, when every tag was in it, imported
/// without `--site`: the main site's tags are written, another site's stay as they
/// are, with one warning for the site, and its items still name them. The warning
/// names no command: the whole set is not for `--site`. What it says, a folder with
/// the site's own files alone, changes them.
#[test]
fn an_old_set_imported_without_a_site_leaves_other_sites_tags_alone() {
    run_test(async {
        let (network, a, b) = (
            main_site(),
            seed_site("s8oa").await,
            seed_site("s8ob").await,
        );
        let m = suffix();
        let shared = format!("old_{m}");
        for site in [&network, &a, &b] {
            make_category(site, &shared, "Shared").await;
        }
        let on_main = make_tag(&network, &shared, "Main then", "main").await;
        make_tag(&a, &shared, "A then", "a").await;
        let parent = make_tag(&b, &shared, "Parent then", "parent").await;
        let theirs = make_tag(&b, &shared, "B then", "b").await;
        b.on(Tag::set_parents(&app().db, theirs, &[parent]))
            .await
            .unwrap();
        let story = make_story(&b, &format!("Old story {m}"), theirs).await;

        // The set the release before wrote: every site's tags, the main site's
        // category, and B's item, which names another of B's tags by now.
        let set = tempfile::tempdir().unwrap();
        let keep = |dir: &Path, names: &[String]| {
            for name in names {
                std::fs::copy(dir.join(name), set.path().join(name)).unwrap();
            }
        };
        let whole = tempfile::tempdir().unwrap();
        export(&network, whole.path()).await;
        keep(
            whole.path(),
            &[
                format!("category.{shared}.yml"),
                format!("tag.{on_main}.yml"),
            ],
        );
        let of_a = taxonomy_of(&a).await;
        keep(
            of_a.0.path(),
            &of_a
                .1
                .keys()
                .filter(|f| f.starts_with("tag."))
                .cloned()
                .collect::<Vec<_>>(),
        );
        let whole = tempfile::tempdir().unwrap();
        export(&b, whole.path()).await;
        keep(
            whole.path(),
            &[
                format!("tag.{parent}.yml"),
                format!("tag.{theirs}.yml"),
                format!("item.{story}.yml"),
            ],
        );
        b.on(async {
            let mut item = trovato_kernel::models::Item::find_by_id(&app().db, story)
                .await
                .unwrap()
                .unwrap();
            item.fields["field_topic"] = json!(parent);
            sqlx::query("UPDATE item SET fields = $2 WHERE id = $1")
                .bind(story)
                .bind(&item.fields)
                .execute(&app().db)
                .await
                .unwrap();
        })
        .await;

        // Since then everybody renamed, and B took the parent away.
        for (site, tag, label) in [(&network, on_main, "Main now"), (&b, theirs, "B now")] {
            site.on(app().state.categories().update_tag(
                tag,
                UpdateTag {
                    label: Some(label.to_string()),
                    description: None,
                    slug: None,
                    weight: Some(5),
                },
            ))
            .await
            .unwrap();
        }
        b.on(Tag::set_parents(&app().db, theirs, &[]))
            .await
            .unwrap();
        app().state.clear_local_caches().await;

        let stored = async || {
            rows(
                &app().db,
                &format!(
                    "SELECT * FROM item WHERE kind = 2 AND tenant_id IN ('{}', '{}') ORDER BY id",
                    a.tenant, b.tenant
                ),
            )
            .await
        };
        let before = stored().await;
        assert_eq!(before.len(), 3);
        for dry_run in [true, false] {
            let answer = import_without_a_site(set.path(), dry_run)
                .await
                .unwrap_or_else(|e| panic!("dry run {dry_run}: {e:#}"));
            assert_eq!(stored().await, before, "dry run {dry_run}");
            let of_a = about_tags_of(&answer, &a);
            assert!(of_a.contains("1 tag"), "{of_a}");
            let of_b = about_tags_of(&answer, &b);
            assert!(of_b.contains("2 tags"), "{of_b}");
            for said in [&of_a, &of_b] {
                assert!(said.contains("only that site's own files"), "{said}");
                for command in ["config import", "--site", &set.path().display().to_string()] {
                    assert!(!said.contains(command), "it names a command: {said}");
                }
            }
            assert_eq!(tags_on(&a, &shared).await, ["A then"]);
            let mut now = tags_on(&b, &shared).await;
            now.sort();
            assert_eq!(now, ["B now", "Parent then"], "dry run {dry_run}");
            let parents = b.on(Tag::get_parents(&app().db, theirs)).await.unwrap();
            assert!(parents.is_empty(), "{parents:?}");
            let main_now = if dry_run { "Main now" } else { "Main then" };
            assert_eq!(tags_on(&network, &shared).await, [main_now]);
        }
        let topic: String =
            sqlx::query_scalar("SELECT fields->>'field_topic' FROM item WHERE id = $1")
                .bind(story)
                .fetch_one(&app().db)
                .await
                .unwrap();
        assert_eq!(topic, theirs.to_string(), "B's item names B's tag");

        // A folder with B's own files alone, into B, changes them.
        let own = tempfile::tempdir().unwrap();
        for tag in [parent, theirs] {
            let name = format!("tag.{tag}.yml");
            std::fs::copy(set.path().join(&name), own.path().join(&name)).unwrap();
        }
        import(&b, own.path(), false).await.expect("into B");
        let mut now = tags_on(&b, &shared).await;
        now.sort();
        assert_eq!(now, ["B then", "Parent then"]);
    });
}

/// An old set holds a tag that is gone since, under a parent another site has: the
/// main site cannot hang it there. The dry run refuses it too, naming both, and
/// nothing of the set is written.
#[test]
fn an_old_sets_tag_under_another_sites_parent_is_refused_before_anything_is_written() {
    run_test(async {
        let (network, b) = (main_site(), seed_site("s8od").await);
        let m = suffix();
        let shared = format!("under_{m}");
        for site in [&network, &b] {
            make_category(site, &shared, "Shared").await;
        }
        let parent = make_tag(&b, &shared, "B parent", "parent").await;
        let child = make_tag(&b, &shared, "B child", "child").await;
        b.on(Tag::set_parents(&app().db, child, &[parent]))
            .await
            .unwrap();
        let (set, _) = taxonomy_of(&b).await;
        b.on(app().state.categories().delete_tag(child))
            .await
            .unwrap();
        for id in ["tags", "topics", "stages", &shared] {
            let _ = std::fs::remove_file(set.path().join(format!("category.{id}.yml")));
        }
        let fresh = Uuid::now_v7();
        std::fs::write(
            set.path().join(format!("tag.{fresh}.yml")),
            json!({ "id": fresh, "category_id": shared, "label": "A new one",
                    "description": null, "slug": "new", "weight": 0, "created": 1, "changed": 1 })
            .to_string(),
        )
        .unwrap();

        // With the parent in the set, and without it.
        let parent_file = set.path().join(format!("tag.{parent}.yml"));
        for in_the_set in [true, false] {
            if !in_the_set {
                std::fs::remove_file(&parent_file).unwrap();
            }
            for dry_run in [true, false] {
                let refused = import_without_a_site(set.path(), dry_run)
                    .await
                    .expect_err(&format!("in the set {in_the_set}, dry run {dry_run}"))
                    .to_string();
                for named in [
                    "B child",
                    &child.to_string(),
                    "B parent",
                    &parent.to_string(),
                ] {
                    assert!(refused.contains(named), "{named}: {refused}");
                }
                assert!(refused.contains(&b.machine), "the parent's site: {refused}");
                assert!(refused.contains("nothing was written"), "{refused}");
                assert!(tags_on(&network, &shared).await.is_empty(), "{refused}");
                assert_eq!(tags_on(&b, &shared).await, ["B parent"]);
            }
        }
        // Without that file the rest loads.
        std::fs::remove_file(set.path().join(format!("tag.{child}.yml"))).unwrap();
        import_without_a_site(set.path(), false)
            .await
            .expect("the rest");
        assert_eq!(tags_on(&network, &shared).await, ["A new one"]);
    });
}

/// Such a tag may be in a category only its site has: that is no reason to refuse
/// the set, since the tag is not written.
#[test]
fn an_old_sets_tag_of_another_site_is_not_checked_against_the_main_sites_categories() {
    run_test(async {
        let b = seed_site("s8oc").await;
        let id = format!("alone_{}", suffix());
        make_category(&b, &id, "Of B alone").await;
        make_tag(&b, &id, "Then", "then").await;
        let (set, _) = taxonomy_of(&b).await;
        for entry in std::fs::read_dir(set.path()).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if name.starts_with("category.") {
                std::fs::remove_file(path).unwrap();
            }
        }
        for dry_run in [true, false] {
            let answer = import_without_a_site(set.path(), dry_run)
                .await
                .unwrap_or_else(|e| panic!("dry run {dry_run}: {e:#}"));
            assert!(about_tags_of(&answer, &b).contains("1 tag"), "{answer}");
        }
        assert_eq!(tags_on(&b, &id).await, ["Then"]);
        assert_eq!(label_on(&main_site(), &id).await, None);
    });
}

/// A site's own old set names a category the main site has and the site was not
/// given: the refusal names the command that gives it.
#[test]
fn a_set_naming_a_category_the_site_lacks_says_how_to_give_it() {
    run_test(async {
        let network = main_site();
        let site = seed_site("s8lk").await;
        let id = format!("lack_{}", suffix());
        make_category(&network, &id, "The main site's").await;
        let tag_file = |of: &str| {
            let dir = tempfile::tempdir().unwrap();
            let tag = Uuid::now_v7();
            std::fs::write(
                dir.path().join(format!("tag.{tag}.yml")),
                json!({ "id": tag, "category_id": of, "label": "Old", "description": null,
                        "slug": "old", "weight": 0, "created": 1, "changed": 1 })
                .to_string(),
            )
            .unwrap();
            dir
        };
        let set = tag_file(&id);
        let refused = import(&site, set.path(), false)
            .await
            .expect_err("the site has no such category")
            .to_string();
        let command = format!("trovato site adopt-template {} category {id}", site.machine);
        assert!(refused.contains(&command), "{refused}");
        // Doing what it says is enough.
        site_templates::adopt(&app().db, &site.machine, "category", &id, false)
            .await
            .expect("adopt it");
        app().state.clear_local_caches().await;
        import(&site, set.path(), false)
            .await
            .expect("now it loads");
        assert_eq!(tags_on(&site, &id).await, ["Old"]);
        // A category nobody has is not to be adopted.
        let refused = import(&site, tag_file(&format!("no_{id}")).path(), false)
            .await
            .expect_err("nobody has it")
            .to_string();
        assert!(!refused.contains("adopt-template"), "{refused}");
    });
}

// ---------------------------------------------------------------------------
// Categories a plugin's owner has
// ---------------------------------------------------------------------------

/// Two sites' groups each own a category of one name: each is read and listed on
/// its group's own site alone.
#[test]
fn an_owned_category_answers_on_its_own_site_alone() {
    run_test(async {
        let (a, b) = (seed_site("s8wa").await, seed_site("s8wb").await);
        let id = format!("boats_{}", suffix());
        let owned = |owner: &str, label: &str| CreateOwned {
            owner_type: "club".to_string(),
            owner_id: owner.to_string(),
            id: id.clone(),
            label: label.to_string(),
            description: None,
            hierarchy: None,
            weight: None,
        };
        let pool = &app().db;
        for (site, owner, label) in [(&a, "rowers", "Boats of A"), (&b, "sailors", "Boats of B")] {
            site.on(owned_vocabulary::create(pool, owned(owner, label)))
                .await
                .unwrap_or_else(|e| panic!("{label}: {e:#}"));
        }
        let again = a
            .on(owned_vocabulary::create(pool, owned("rowers", "Again")))
            .await
            .expect_err("the name is taken on the site");
        assert_eq!(
            again.downcast_ref::<CreateRefused>(),
            Some(&CreateRefused::Exists)
        );
        for (site, owner, label) in [(&a, "rowers", "Boats of A"), (&b, "sailors", "Boats of B")] {
            let (own, others, owners) = site
                .on(async {
                    let other = if owner == "rowers" {
                        "sailors"
                    } else {
                        "rowers"
                    };
                    (
                        Category::list_owned(pool, "club", owner).await.unwrap(),
                        Category::list_owned(pool, "club", other).await.unwrap(),
                        Category::owners(pool).await.unwrap(),
                    )
                })
                .await;
            assert_eq!(own.len(), 1);
            assert_eq!(own[0].label, label);
            assert!(others.is_empty(), "{others:?}");
            assert_eq!(owners, [("club".to_string(), owner.to_string())]);
        }
        let on_main = main_site().on(Category::find_by_id(pool, &id)).await;
        assert!(on_main.unwrap().is_none());
    });
}

/// The upgrade gave the main site a copy of a category that a club of another site
/// owns, for a tag of the main site in it. It is as closed there as it was: a
/// visitor, an account and an editor see neither its name nor its description, and
/// every page that meets the tag answers. The club can go, and a category
/// administrator can delete the copy, its tag included.
#[test]
fn a_clubs_category_the_upgrade_copied_is_shown_to_nobody_new() {
    run_test(async {
        let network = main_site();
        let pool = &app().db;
        let (harbour, club): (Uuid, String) = sqlx::query_as(
            "SELECT t.id, c.owner_id FROM category c JOIN tenant t ON t.id = c.tenant_id \
             WHERE c.id = $1 AND t.machine_name = 'harbour'",
        )
        .bind(HARBOUR_BOATS)
        .fetch_one(pool)
        .await
        .unwrap();
        let club: Uuid = club.parse().unwrap();
        let lost = network
            .on(Tag::find_by_slug(pool, HARBOUR_BOATS, "lost-oar"))
            .await
            .unwrap()
            .expect("the tag is the main site's still");
        let story = make_story(&network, "Found at sea", lost.id).await;

        let prefix = format!("s8-boats-{}", suffix());
        let listing = tag_page_gather(&prefix, HARBOUR_BOATS).await;
        let feed: GatherQuery = serde_json::from_value(json!({
            "query_id": format!("s8_feed_{prefix}"),
            "label": "A feed",
            "definition": { "base_table": "item", "item_type": story_type().await,
                            "sorts": [{ "field": "title", "direction": "asc", "nulls": null }] },
            "display": { "format": "list", "items_per_page": 50,
                         "feed": { "path": format!("/{prefix}-feed/feed.xml") } },
            "plugin": "core"
        }))
        .expect("the gather");
        network
            .on(app().state.gather().register_query(feed.clone()))
            .await
            .expect("register the feed");

        // An account, and one that edits every item.
        let account = async |permissions: &[&str]| {
            let name = format!("s8club{}", suffix());
            app()
                .create_test_user(&name, PASSWORD, &format!("{name}@example.com"))
                .await;
            let role = common::create_test_role(app(), &name).await;
            for permission in permissions {
                sqlx::query("INSERT INTO role_permissions (role_id, permission) VALUES ($1, $2)")
                    .bind(role)
                    .bind(permission)
                    .execute(pool)
                    .await
                    .unwrap();
            }
            sqlx::query(
                "INSERT INTO user_roles (user_id, role_id) SELECT id, $2 FROM users WHERE name = $1",
            )
            .bind(&name)
            .bind(role)
            .execute(pool)
            .await
            .unwrap();
            let id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
                .bind(&name)
                .fetch_one(pool)
                .await
                .unwrap();
            (id, Browser::signed_in(&network, &name).await)
        };
        let (editor_id, editor) = account(&["edit any content", "access content"]).await;
        let edit = format!("/item/{story}/edit");
        for (who, browser) in [
            ("a visitor", Browser::anonymous(&network)),
            ("an account", account(&["access content"]).await.1),
            (
                "an editor",
                Browser {
                    host: editor.host.clone(),
                    ip: editor.ip.clone(),
                    cookies: editor.cookies.clone(),
                },
            ),
        ] {
            let closed = |path: &str, page: &str| {
                for text in ["Harbour boats", "Where the boats lie", "Lost oar"] {
                    assert!(
                        !page.contains(text),
                        "{who} reads {text:?} at {path}: {page}"
                    );
                }
            };
            for path in [
                format!("/api/v1/category/{HARBOUR_BOATS}"),
                format!("/api/v1/category/{HARBOUR_BOATS}/tags"),
                format!("/api/v1/category/{HARBOUR_BOATS}/roots"),
                format!("/api/v1/tag/{}", lost.id),
                format!("/api/v1/tag/{}/ancestors", lost.id),
            ] {
                let (status, page) = browser.get(&path).await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{who} {path}: {page}");
                closed(&path, &page);
            }
            for path in ["/api/v1/categories", "/topics", &format!("/item/{story}")] {
                closed(path, &browser.page(path).await);
            }
        }
        let page = editor.page(&edit).await;
        // The form names the tag the item has, as it did, and not the club's category.
        for text in ["Harbour boats", "Where the boats lie"] {
            assert!(!page.contains(text), "the edit form prints {text:?}");
        }
        // Who may not see the tag may still save the item that names it.
        let saved = network
            .on(app().state.items().update(
                story,
                serde_json::from_value::<UpdateItem>(json!({
                    "title": "Found at sea again", "fields": { "field_topic": lost.id },
                }))
                .expect("a change"),
                &UserContext::authenticated(
                    editor_id,
                    vec!["edit any content".to_string(), "access content".to_string()],
                ),
            ))
            .await
            .expect("an editor saves it")
            .expect("the item is there");
        assert_eq!(saved.fields["field_topic"], json!(lost.id));
        let (status, page) = get_route(&network, &listing, &format!("/{prefix}/lost-oar")).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "a visitor's tag page: {page}"
        );
        let router = trovato_kernel::routes::feed::build_feed_router(std::slice::from_ref(&feed));
        for file in ["feed.xml", "feed.atom"] {
            let (status, page) =
                serve(&network, router.clone(), &format!("/{prefix}-feed/{file}")).await;
            assert_eq!(status, StatusCode::OK, "{file}: {page}");
            assert!(page.contains("Found at sea"), "{file}: {page}");
            assert!(!page.contains("Lost oar"), "{file}: {page}");
        }

        // The club goes, on its own site: the copy and its tag stay.
        let gone = tenant_scope::scope(
            scope_of(harbour),
            app().state.items().delete(club, &admin()),
        )
        .await;
        gone.expect("delete the club");
        app().state.clear_local_caches().await;
        assert_eq!(count_tags(pool, DEFAULT_TENANT_ID, HARBOUR_BOATS).await, 1);

        // A category administrator sees it and deletes it.
        let browser = Browser::owner_of(&network).await;
        let list = browser.page("/admin/structure/categories").await;
        assert!(list.contains("Harbour boats"), "{list}");
        let tags = format!("/admin/structure/categories/{HARBOUR_BOATS}/tags");
        assert!(browser.page(&tags).await.contains("Lost oar"));
        let form = format!("/admin/structure/categories/{HARBOUR_BOATS}/edit");
        assert!(browser.page(&form).await.contains("Where the boats lie"));
        let (status, page) = browser
            .submit(
                &format!("/admin/structure/categories/{HARBOUR_BOATS}/delete"),
                "category_delete_form",
                "",
            )
            .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{page}");
        assert_eq!(count_tags(pool, DEFAULT_TENANT_ID, HARBOUR_BOATS).await, 0);
        let left: Vec<String> = rows_of(pool, HARBOUR_BOATS)
            .await
            .into_iter()
            .map(|r| r.0)
            .collect();
        assert_eq!(left, ["harbour"], "the club's own site keeps its category");
        browser.page(&format!("/item/{story}")).await;
    });
}

// ---------------------------------------------------------------------------
// At the same time
// ---------------------------------------------------------------------------

/// Of two creations of one category at once one is made and the other is told
/// the name is taken; on two sites both are made.
#[test]
fn two_creations_at_once_make_one_category_on_each_site() {
    run_test(async {
        let (a, b) = (seed_site("s8ra").await, seed_site("s8rb").await);
        for _ in 0..5 {
            let id = format!("race_{}", suffix());
            let make = |site: &'static str, tenant: Uuid| {
                let id = id.clone();
                tokio::spawn(tenant_scope::scope(scope_of(tenant), async move {
                    app()
                        .state
                        .categories()
                        .create_category(category(&id, site))
                        .await
                }))
            };
            let running = [
                make("A", a.tenant),
                make("A", a.tenant),
                make("A", a.tenant),
                make("B", b.tenant),
            ];
            let mut made: Vec<Result<Category, String>> = Vec::new();
            for one in running {
                made.push(one.await.unwrap().map_err(|e| format!("{e:#}")));
            }
            assert_eq!(made[..3].iter().filter(|r| r.is_ok()).count(), 1);
            for refused in made[..3].iter().filter_map(|r| r.as_ref().err()) {
                assert!(refused.contains("already exists"), "{refused}");
                assert!(!refused.contains("constraint"), "{refused}");
            }
            assert!(made[3].is_ok(), "{:?}", made[3]);
            assert_eq!(rows_of(&app().db, &id).await.len(), 2);
        }
    });
}

/// Tags made while their category is deleted go with it or are refused: none is
/// left in no category, and another site's category is not waited for.
#[test]
fn a_deletion_and_new_tags_at_once_leave_no_tag_behind() {
    run_test(async {
        let (a, b) = (seed_site("s8xa").await, seed_site("s8xb").await);
        for _ in 0..3 {
            let id = format!("gone_{}", suffix());
            make_category(&a, &id, "Going").await;
            make_category(&b, &id, "Staying").await;
            let mut tasks = Vec::new();
            for n in 0..6 {
                for tenant in [a.tenant, b.tenant] {
                    let id = id.clone();
                    tasks.push(tokio::spawn(tenant_scope::scope(
                        scope_of(tenant),
                        async move {
                            let made = app()
                                .state
                                .categories()
                                .create_tag(tag(&id, &format!("T{n}"), &format!("t{n}")))
                                .await;
                            made.map(|_| ()).map_err(|e| format!("{e:#}"))
                        },
                    )));
                }
            }
            let deletion = {
                let id = id.clone();
                tokio::spawn(tenant_scope::scope(scope_of(a.tenant), async move {
                    app().state.categories().delete_category(&id).await
                }))
            };
            assert!(deletion.await.unwrap().expect("the deletion"));
            for task in tasks {
                if let Err(refused) = task.await.unwrap() {
                    assert!(refused.contains("category not found"), "{refused}");
                }
            }
            assert_eq!(count_tags(&app().db, a.tenant, &id).await, 0);
            assert_eq!(count_tags(&app().db, b.tenant, &id).await, 6);
        }
    });
}

// ---------------------------------------------------------------------------
// Tags with fields of their own
// ---------------------------------------------------------------------------

/// A tag type `name` every site has: a tag's own fields and `added`.
async fn tag_type(name: &str, added: Value) {
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings, kind) \
         SELECT $1, $1, '', true, title_label, 'trovato_probe', \
                jsonb_set(settings, '{fields}', settings -> 'fields' || $2), 'tag' \
         FROM item_type WHERE type = 'tag'",
    )
    .bind(name)
    .bind(added)
    .execute(&app().db)
    .await
    .expect("seed a tag type");
    app().state.content_types().reload_from_db().await.unwrap();
}

/// The category `id` on each of `sites`, its tags of the type beside the site.
async fn typed_categories(id: &str, sites: &[(&Site, &str)]) {
    for (site, tag_type) in sites {
        make_category(site, id, "Shared").await;
        sqlx::query("UPDATE category SET tag_type = $3 WHERE id = $1 AND tenant_id = $2")
            .bind(id)
            .bind(site.tenant)
            .bind(tag_type)
            .execute(&app().db)
            .await
            .unwrap();
    }
}

fn added_field(name: &str, kind: Value, settings: Value) -> Value {
    json!({ "field_name": name, "field_type": kind, "label": name, "required": false,
            "cardinality": 1, "settings": settings, "personal_data": false })
}

/// The stored type and the added fields of the tag `id`.
async fn stored_tag(id: Uuid) -> (String, Value) {
    sqlx::query_as(
        "SELECT type::text, fields - ARRAY['description', 'weight', 'slug', 'parent'] \
         FROM item WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&app().db)
    .await
    .unwrap()
}

/// Two sites have a category of one machine name whose tags are of two types: each
/// site's tag form asks for the fields of its own type and saves them, and the
/// address of a tag leads to its list on its own site alone.
#[test]
fn a_tag_form_has_the_fields_of_its_own_sites_tag_type() {
    run_test(async {
        let (a, b) = (seed_site("s8ta").await, seed_site("s8tb").await);
        let m = suffix();
        let (id, short, deep) = (format!("typed_{m}"), format!("s8_s{m}"), format!("s8_d{m}"));
        let text = json!({ "Text": { "max_length": null } });
        tag_type(
            &short,
            json!([added_field("field_mark", text.clone(), json!({}))]),
        )
        .await;
        tag_type(&deep, json!([added_field("field_depth", text, json!({}))])).await;
        typed_categories(&id, &[(&main_site(), "tag"), (&a, &short), (&b, &deep)]).await;

        let add = format!("/admin/structure/categories/{id}/tags/add");
        let mut made = Vec::new();
        for (site, own, other, of) in [
            (&a, "field_mark", "field_depth", &short),
            (&b, "field_depth", "field_mark", &deep),
        ] {
            let browser = Browser::owner_of(site).await;
            let form = browser.page(&add).await;
            assert!(form.contains(&format!("name=\"{own}\"")), "{own}: {form}");
            assert!(!form.contains(other), "{other} on {}: {form}", site.machine);
            let (status, body) = browser
                .submit(
                    &add,
                    "category_tag_form",
                    &format!("label=North&slug=north&{own}=First"),
                )
                .await;
            assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
            let tag = site
                .on(Tag::find_by_slug(&app().db, &id, "north"))
                .await
                .unwrap()
                .expect("the tag")
                .id;
            assert_eq!(stored_tag(tag).await, (of.clone(), json!({ own: "First" })));

            assert_eq!(tags_on(site, &id).await, ["North"], "cached");
            let edit = format!("/admin/structure/tags/{tag}/edit");
            let form = browser.page(&edit).await;
            assert!(form.contains("First") && !form.contains(other), "{form}");
            let (status, body) = browser
                .submit(
                    &edit,
                    "category_tag_form",
                    &format!("label=South&slug=north&{own}=Second"),
                )
                .await;
            assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
            // The list is not one from before the change.
            assert_eq!(tags_on(site, &id).await, ["South"]);
            made.push((browser, tag, own));
        }
        for (_, tag, own) in &made {
            assert_eq!(stored_tag(*tag).await.1, json!({ *own: "Second" }));
        }
        assert!(tags_on(&main_site(), &id).await.is_empty());
        let (of_a, of_b) = (&made[0], &made[1]);
        for ((browser, own, _), (_, theirs, _)) in [(of_a, of_b), (of_b, of_a)] {
            let (status, _) = browser.get(&format!("/item/{own}")).await;
            assert_eq!(status, StatusCode::MOVED_PERMANENTLY, "to its list");
            let (status, _) = browser.get(&format!("/item/{theirs}")).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "another site's tag");
            let (status, _) = browser
                .get(&format!("/admin/structure/tags/{theirs}/edit"))
                .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "another site's tag");
        }
    });
}

/// A tag file with `fields` is judged by the tag type of the category of the site it
/// is imported into, whatever type another site's category of the name has; and each
/// site's export has its own tag's fields.
#[test]
fn an_imported_tags_fields_are_judged_by_its_own_sites_tag_type() {
    run_test(async {
        let network = main_site();
        let m = suffix();
        let (id, short, long) = (
            format!("judged_{m}"),
            format!("s8_s{m}"),
            format!("s8_l{m}"),
        );
        let field = |max: Value| {
            json!([added_field(
                "field_mark",
                json!({ "Text": { "max_length": max } }),
                json!({})
            )])
        };
        tag_type(&short, field(json!(3))).await;
        tag_type(&long, field(Value::Null)).await;
        let (a, b) = (seed_site("s8ja").await, seed_site("s8jb").await);
        // The short one first and last, so that no order of the rows hides a mix.
        typed_categories(&id, &[(&a, &short), (&network, &long), (&b, &short)]).await;
        let c = seed_site("s8jc").await;
        typed_categories(&id, &[(&c, &long)]).await;

        let file = |label: &str| {
            let (tag, set) = (Uuid::now_v7(), tempfile::tempdir().unwrap());
            std::fs::write(
                set.path().join(format!("tag.{tag}.yml")),
                format!(
                    "id: {tag}\ncategory_id: {id}\nlabel: {label}\nslug: {}\nweight: 0\n\
                     created: 1\nchanged: 1\nfields:\n  field_mark: abcdef\n",
                    label.to_lowercase()
                ),
            )
            .unwrap();
            (tag, set)
        };
        for site in [&a, &b] {
            let (tag, set) = file("Long");
            let refused = import(site, set.path(), false)
                .await
                .expect_err("a mark of six letters where three fit");
            assert!(refused.to_string().contains("field_mark"), "{refused}");
            let there: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE id = $1")
                .bind(tag)
                .fetch_one(&app().db)
                .await
                .unwrap();
            assert_eq!(there, 0, "nothing is written");
        }
        let (tag, set) = file("Fits");
        import(&c, set.path(), false)
            .await
            .expect("a mark that fits");
        assert_eq!(
            stored_tag(tag).await,
            (long.clone(), json!({ "field_mark": "abcdef" }))
        );
        let (main_tag, set) = file("Main");
        import_without_a_site(set.path(), false)
            .await
            .expect("a mark that fits on the main site");
        assert_eq!(stored_tag(main_tag).await.0, long);

        // Site C's file in a set imported without a site changes nothing of C's.
        let (_, files) = taxonomy_of(&c).await;
        let name = format!("tag.{tag}.yml");
        assert!(
            files[&name].contains("field_mark: abcdef"),
            "{}",
            files[&name]
        );
        let set = tempfile::tempdir().unwrap();
        std::fs::write(
            set.path().join(&name),
            files[&name].replace("abcdef", "changed"),
        )
        .unwrap();
        let said = import_without_a_site(set.path(), false).await.unwrap();
        about_tags_of(&said, &c);
        assert_eq!(stored_tag(tag).await.1, json!({ "field_mark": "abcdef" }));
        let (_, of_main) = taxonomy_of(&network).await;
        assert!(of_main[&format!("tag.{main_tag}.yml")].contains("field_mark: abcdef"));
        assert!(!of_main.contains_key(&name));
    });
}

/// A tag's own category field holds tags of its site: a file that names another
/// site's tag, in a category of the same machine name, is refused with and without
/// `--site`.
#[test]
fn a_tags_category_field_takes_no_other_sites_tag() {
    run_test(async {
        let (network, a) = (main_site(), seed_site("s8na").await);
        let m = suffix();
        let (id, near) = (format!("near_{m}"), format!("s8_n{m}"));
        for site in [&network, &a] {
            make_category(site, &id, "Shared").await;
        }
        tag_type(
            &near,
            json!([added_field(
                "field_near",
                json!({ "CategoryReference": id }),
                json!({})
            )]),
        )
        .await;
        sqlx::query("UPDATE category SET tag_type = $2 WHERE id = $1")
            .bind(&id)
            .bind(&near)
            .execute(&app().db)
            .await
            .unwrap();
        let on_main = make_tag(&network, &id, "On main", "there").await;
        let on_a = make_tag(&a, &id, "On A", "there").await;
        let file = |names: Uuid| {
            let (tag, set) = (Uuid::now_v7(), tempfile::tempdir().unwrap());
            std::fs::write(
                set.path().join(format!("tag.{tag}.yml")),
                format!(
                    "id: {tag}\ncategory_id: {id}\nlabel: Names one\nweight: 0\ncreated: 1\n\
                     changed: 1\nfields:\n  field_near:\n  - {names}\n"
                ),
            )
            .unwrap();
            (tag, set)
        };
        for (theirs, own, site) in [(on_a, on_main, None), (on_main, on_a, Some(&a))] {
            let run = async |set: &Path| match site {
                Some(site) => import(site, set, false).await,
                None => import_without_a_site(set, false).await,
            };
            let (_, set) = file(theirs);
            let refused = run(set.path()).await.expect_err("another site's tag");
            assert!(refused.to_string().contains("field_near"), "{refused}");
            let (tag, set) = file(own);
            run(set.path()).await.expect("a tag of its own site");
            assert_eq!(stored_tag(tag).await.1, json!({ "field_near": [own] }));
        }
    });
}

/// A comment's category field keeps to the comment's site: a thread shows neither
/// the label of another site's tag, whose category has the same machine name, nor
/// that of an owner's category its reader may not see, and a comment cannot be
/// saved with another site's.
#[test]
fn a_comment_shows_and_takes_no_other_sites_tag() {
    run_test(async {
        let (a, b) = (seed_site("s8ka").await, seed_site("s8kb").await);
        let m = suffix();
        let (id, private) = (format!("moods_{m}"), format!("owned_{m}"));
        make_category(&a, &id, "Moods").await;
        make_category(&b, &id, "Moods").await;
        let ours = make_tag(&a, &id, &format!("Ours {m}"), "ours").await;
        let theirs = make_tag(&b, &id, &format!("Theirs {m}"), "theirs").await;
        a.on(owned_vocabulary::create(
            &app().db,
            CreateOwned {
                owner_type: "club".to_string(),
                owner_id: format!("club-{m}"),
                id: private.clone(),
                label: "Private".to_string(),
                description: None,
                hierarchy: None,
                weight: None,
            },
        ))
        .await
        .expect("an owned category");
        let hidden = make_tag(&a, &private, &format!("Hidden {m}"), "hidden").await;

        // Each category in a field of its own, as a field takes one category's tags.
        let (said, host) = (format!("s8_c{m}"), format!("s8_h{m}"));
        let many = |name: &str, of: &str| {
            let mut field = added_field(name, json!({ "CategoryReference": of }), json!({}));
            field["cardinality"] = json!(-1);
            field
        };
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings, kind) \
             SELECT $1, $1, '', has_title, title_label, 'trovato_probe', \
                    jsonb_set(settings, '{fields}', settings -> 'fields' || $2), 'comment' \
             FROM item_type WHERE type = 'comment' \
             UNION ALL SELECT $3, $3, '', true, 'Title', 'trovato_probe', $4, 'content'",
        )
        .bind(&said)
        .bind(json!([many("field_moods", &id), many("field_owned", &private)]))
        .bind(&host)
        .bind(json!({ "fields": [], "comment_type": said }))
        .execute(&app().db)
        .await
        .expect("seed the types");
        app().state.content_types().reload_from_db().await.unwrap();
        let item = a
            .on(app().state.items().create(
                CreateItem {
                    item_type: host.clone(),
                    title: format!("Host {m}"),
                    author_id: a.owner,
                    status: Some(1),
                    promote: None,
                    sticky: None,
                    fields: Some(json!({})),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: None,
                },
                &admin(),
            ))
            .await
            .expect("the host")
            .id;
        let who = admin();
        let say = |words: &'static str, tag: Uuid| {
            a.on(app().state.items().post_comment(
                NewComment {
                    host_id: item,
                    parent_id: None,
                    subject: None,
                    body: Some(words.to_string()),
                    body_format: None,
                },
                json!({ "field_moods": [tag] }).as_object().cloned(),
                None,
                None,
                &who,
            ))
        };
        let comment = say("In my words", ours).await.expect("a comment").id;
        let refused = say("Not mine", theirs).await;
        assert!(refused.is_err(), "another site's tag is saved");

        // As stored by a release, or an import, that did not check.
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(comment)
            .bind(json!({ "field_moods": [ours, theirs], "field_owned": [hidden] }))
            .execute(&app().db)
            .await
            .unwrap();
        app().state.clear_local_caches().await;
        let page = Browser::anonymous(&a).page(&format!("/item/{item}")).await;
        assert!(page.contains("In my words"), "{page}");
        assert!(
            page.contains(&format!("Ours {m}")),
            "its own is drawn: {page}"
        );
        for not_ours in ["Theirs", "Hidden"] {
            assert!(
                !page.contains(&format!("{not_ours} {m}")),
                "{not_ours}: {page}"
            );
        }
    });
}

/// A tag type `name` with one text field `field` of at most `max` characters.
async fn marked_type(name: &str, field: &str, max: Value) {
    let text = json!({ "Text": { "max_length": max } });
    tag_type(name, json!([added_field(field, text, json!({}))])).await;
}

/// The tag type of `site`'s category `id`.
async fn type_on(site: &Site, id: &str) -> Option<String> {
    sqlx::query_scalar("SELECT tag_type::text FROM category WHERE id = $1 AND tenant_id = $2")
        .bind(id)
        .bind(site.tenant)
        .fetch_optional(&app().db)
        .await
        .unwrap()
}

/// A config set of `files`, name and text.
fn set_of(files: &[(String, String)]) -> tempfile::TempDir {
    let set = tempfile::tempdir().unwrap();
    for (name, text) in files {
        std::fs::write(set.path().join(name), text).unwrap();
    }
    set
}

fn category_file(id: &str, label: &str, tag_type: Option<&str>) -> (String, String) {
    let line = tag_type.map_or_else(String::new, |t| format!("tag_type: {t}\n"));
    (
        format!("category.{id}.yml"),
        format!("id: {id}\nlabel: {label}\ndescription: null\nhierarchy: 2\nweight: 0\n{line}"),
    )
}

/// The dry run and the import of `set` into `site` are both refused with the same
/// words, which are returned.
async fn refused_twice(site: &Site, set: &tempfile::TempDir) -> String {
    let dry = import(site, set.path(), true).await.expect_err("dry run");
    let real = import(site, set.path(), false).await.expect_err("import");
    assert_eq!(dry.to_string(), real.to_string());
    assert!(real.to_string().contains("nothing was written"), "{real}");
    real.to_string()
}

/// The set of one site, loaded into a site that lacks the category, makes it with
/// its tag type: the tag's own fields are checked and its form shows them, and the
/// other site's export has the same files again. A category of plain tags names no
/// type in its file.
#[test]
fn a_category_goes_to_another_site_with_its_tag_type() {
    run_test(async {
        let m = suffix();
        let (id, short) = (format!("trav_{m}"), format!("s8_t{m}"));
        marked_type(&short, "field_mark", json!(3)).await;
        let (a, b) = (seed_site("s8va").await, seed_site("s8vb").await);
        typed_categories(&id, &[(&a, &short)]).await;
        let browser = Browser::owner_of(&a).await;
        let (status, body) = browser
            .submit(
                &format!("/admin/structure/categories/{id}/tags/add"),
                "category_tag_form",
                "label=North&slug=north&field_mark=abc",
            )
            .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");

        let of = async |site: &Site| -> Vec<(String, String)> {
            let (_, files) = taxonomy_of(site).await;
            files.into_iter().filter(|(_, t)| t.contains(&id)).collect()
        };
        let (_, all) = taxonomy_of(&a).await;
        assert!(all[&format!("category.{id}.yml")].contains(&format!("tag_type: {short}\n")));
        assert!(!all["category.topics.yml"].contains("tag_type"), "{all:?}");
        let files = of(&a).await;
        assert_eq!(files.len(), 2, "the category and its tag: {files:?}");

        // The limit of the type holds on the way in.
        let long: Vec<(String, String)> = files
            .iter()
            .map(|(n, t)| {
                (
                    n.clone(),
                    t.replace("field_mark: abc", "field_mark: abcdefgh"),
                )
            })
            .collect();
        let refused = refused_twice(&b, &set_of(&long)).await;
        assert!(refused.contains("field_mark"), "{refused}");
        assert_eq!(type_on(&b, &id).await, None, "nothing is written");

        let set = set_of(&files);
        import(&b, set.path(), true).await.expect("the dry run");
        import(&b, set.path(), false).await.expect("the import");
        assert_eq!(type_on(&b, &id).await.as_ref(), Some(&short));
        let tag = b
            .on(Tag::find_by_slug(&app().db, &id, "north"))
            .await
            .unwrap()
            .expect("the tag")
            .id;
        assert_eq!(
            stored_tag(tag).await,
            (short.clone(), json!({ "field_mark": "abc" }))
        );
        let form = Browser::owner_of(&b)
            .await
            .page(&format!("/admin/structure/tags/{tag}/edit"))
            .await;
        assert!(form.contains("name=\"field_mark\""), "{form}");

        // The same files, but for the tag's id, which the first site holds, and
        // the times of its writes.
        let alike = |files: Vec<(String, String)>| -> Vec<String> {
            files
                .into_iter()
                .map(|(_, text)| {
                    text.lines()
                        .filter(|l| {
                            !(text.contains("category_id:") && l.starts_with("id: ")
                                || l.starts_with("created: ")
                                || l.starts_with("changed: "))
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .collect()
        };
        assert_eq!(alike(of(&b).await), alike(files));
        // And a second import of its own export changes nothing.
        let (own, _) = taxonomy_of(&b).await;
        let again = import(&b, own.path(), false).await.expect("its own export");
        assert!(again.contains("counts: {}"), "{again}");
    });
}

/// A category file that names a tag type the site does not have is refused before
/// anything is written, in a dry run too, unless the set brings the type. Only the main
/// site takes a tag type from a set; the others get a copy with the command the refusal
/// names.
#[test]
fn a_category_file_needs_its_tag_type() {
    run_test(async {
        let m = suffix();
        let (id, kind) = (format!("need_{m}"), format!("s8_w{m}"));
        let site = seed_site("s8wa").await;
        let file = category_file(&id, "Needs one", Some(&kind));
        let refused = refused_twice(&site, &set_of(std::slice::from_ref(&file))).await;
        assert!(refused.contains(&kind), "{refused}");
        assert!(
            refused.contains(&format!("adopt-template {} item_type {kind}", site.machine)),
            "says what to do: {refused}"
        );
        assert_eq!(type_on(&site, &id).await, None);
        let dir = set_of(std::slice::from_ref(&file));
        let refused = import_without_a_site(dir.path(), false)
            .await
            .expect_err("main");
        assert!(
            refused.to_string().contains("add that tag type"),
            "{refused}"
        );
        assert_eq!(type_on(&main_site(), &id).await, None);
        // A type of content is no tag type.
        let story = category_file(&id, "Needs one", Some(story_type().await));
        refused_twice(&site, &set_of(&[story])).await;

        // With the type and a tag in the set: type, category, tag.
        let mut settings: Value =
            sqlx::query_scalar("SELECT settings FROM item_type WHERE type = 'tag'")
                .fetch_one(&app().db)
                .await
                .unwrap();
        let text = json!({ "Text": { "max_length": null } });
        settings["fields"]
            .as_array_mut()
            .unwrap()
            .push(added_field("field_mark", text, json!({})));
        let brought = |kind_of: &str| {
            (
                format!("item_type.{kind}.yml"),
                format!(
                    "type: {kind}\nlabel: {kind}\ndescription: null\nhas_title: true\n\
                     title_label: Label\nplugin: core\nkind: {kind_of}\nsettings: {settings}\n"
                ),
            )
        };
        refused_twice(&site, &set_of(&[brought("content"), file.clone()])).await;
        let a_tag = || {
            let tag = Uuid::now_v7();
            let text = format!(
                "id: {tag}\ncategory_id: {id}\nlabel: New\nweight: 0\ncreated: 1\nchanged: 1\n\
                 fields:\n  field_mark: brought\n"
            );
            (tag, (format!("tag.{tag}.yml"), text))
        };
        let (tag, tag_file) = a_tag();
        let set = set_of(&[brought("tag"), file.clone(), tag_file]);
        let refused = refused_twice(&site, &set).await;
        assert!(refused.contains("adopt-template"), "{refused}");
        import_without_a_site(set.path(), true)
            .await
            .expect("the dry run");
        import_without_a_site(set.path(), false)
            .await
            .expect("the whole set");
        assert_eq!(type_on(&main_site(), &id).await.as_ref(), Some(&kind));
        let brought = (kind.clone(), json!({ "field_mark": "brought" }));
        assert_eq!(stored_tag(tag).await, brought);

        site_templates::adopt(&app().db, &site.machine, "item_type", &kind, false)
            .await
            .expect("the command the refusal names");
        app().state.clear_local_caches().await;
        let (tag, tag_file) = a_tag();
        let set = set_of(&[file, tag_file]);
        import(&site, set.path(), false)
            .await
            .expect("import again");
        assert_eq!(stored_tag(tag).await, brought);
    });
}

/// The tag type of a category changes only while it has no tag, by an import and by
/// `adopt-template --replace` alike; a refusal says why and changes nothing. A file
/// that names no type leaves the one there is.
#[test]
fn a_category_with_tags_keeps_its_tag_type() {
    run_test(async {
        let m = suffix();
        let (id, old, new) = (format!("keep_{m}"), format!("s8_o{m}"), format!("s8_n{m}"));
        marked_type(&old, "field_old", json!(3)).await;
        marked_type(&new, "field_new", Value::Null).await;
        let site = seed_site("s8xa").await;
        typed_categories(&id, &[(&main_site(), &new), (&site, &old)]).await;
        site.on(app()
            .state
            .categories()
            .update_category(&id, relabel("Its own")))
            .await
            .unwrap();
        let tag = make_tag(&site, &id, "North", "north").await;
        let adopt = || site_templates::adopt(&app().db, &site.machine, "category", &id, true);

        let refused = adopt().await.expect_err("it has a tag").to_string();
        for says in ["keeps its type", "Delete its tags first", &old, &new] {
            assert!(refused.contains(says), "{says}: {refused}");
        }
        let theirs = category_file(&id, "Another", Some(&new));
        let refused = refused_twice(&site, &set_of(std::slice::from_ref(&theirs))).await;
        assert!(refused.contains("Delete its tags first"), "{refused}");
        let unnamed = async |label: &str| {
            let set = set_of(&[category_file(&id, label, None)]);
            import(&site, set.path(), false).await.expect("no type");
            assert_eq!(label_on(&site, &id).await.as_deref(), Some(label));
            assert_eq!(type_on(&site, &id).await.as_ref(), Some(&old));
        };
        assert_eq!(label_on(&site, &id).await.as_deref(), Some("Its own"));
        unnamed("Renamed").await;
        assert_eq!(stored_tag(tag).await.0, old);

        site.on(app().state.categories().delete_tag(tag))
            .await
            .unwrap();
        unnamed("Empty").await;
        adopt().await.expect("it has no tag");
        assert_eq!(type_on(&site, &id).await.as_ref(), Some(&new));
        let back = set_of(&[category_file(&id, "Another", Some(&old))]);
        import(&site, back.path(), false)
            .await
            .expect("it has no tag");
        assert_eq!(type_on(&site, &id).await.as_ref(), Some(&old));
    });
}

/// A tag whose category was given another type by a statement of an operator's own:
/// its form shows the fields of the type the tag has, its save and an import are
/// judged by that type, and the add form has the category's.
#[test]
fn a_tag_is_edited_with_the_fields_of_its_own_type() {
    run_test(async {
        let m = suffix();
        let (id, old, new) = (format!("own_{m}"), format!("s8_p{m}"), format!("s8_q{m}"));
        marked_type(&old, "field_old", json!(3)).await;
        marked_type(&new, "field_new", Value::Null).await;
        let site = seed_site("s8ya").await;
        typed_categories(&id, &[(&site, &old)]).await;
        let tag = make_tag(&site, &id, "North", "north").await;
        sqlx::query("UPDATE category SET tag_type = $3 WHERE id = $1 AND tenant_id = $2")
            .bind(&id)
            .bind(site.tenant)
            .bind(&new)
            .execute(&app().db)
            .await
            .unwrap();
        let browser = Browser::owner_of(&site).await;
        let has = |form: &str| {
            ["field_old", "field_new"].map(|f| form.contains(&format!("name=\"{f}\"")))
        };
        let add = format!("/admin/structure/categories/{id}/tags/add");
        assert_eq!(has(&browser.page(&add).await), [false, true]);
        let edit = format!("/admin/structure/tags/{tag}/edit");
        assert_eq!(has(&browser.page(&edit).await), [true, false]);
        let save = async |mark: &str| {
            let fields = format!("label=North&slug=north&field_old={mark}&field_new=No");
            browser.submit(&edit, "category_tag_form", &fields).await
        };
        let (status, body) = save("abcdef").await;
        assert_eq!(status, StatusCode::OK, "six letters where three fit");
        assert_eq!(has(&body), [true, false]);
        let (status, body) = save("abc").await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        let kept = (old, json!({ "field_old": "abc" }));
        assert_eq!(stored_tag(tag).await, kept);

        let (_, files) = taxonomy_of(&site).await;
        let name = format!("tag.{tag}.yml");
        let long = files[&name].replace("field_old: abc", "field_old: abcdef");
        let refused = refused_twice(&site, &set_of(&[(name, long)])).await;
        assert!(refused.contains("field_old"), "{refused}");
        assert_eq!(stored_tag(tag).await, kept);
    });
}

/// A new tag that waits while its category gets another tag type is not made of the
/// type it was judged by.
#[test]
fn a_new_tag_and_a_change_of_the_tag_type_at_once() {
    run_test(async {
        let m = suffix();
        let (id, new) = (format!("race_{m}"), format!("s8_r{m}"));
        marked_type(&new, "field_new", Value::Null).await;
        let site = seed_site("s8za").await;
        make_category(&site, &id, "Raced").await;
        let mut tx = app().db.begin().await.unwrap();
        let change: i32 = sqlx::query_scalar(
            "UPDATE category SET tag_type = $3 WHERE id = $1 AND tenant_id = $2 \
             RETURNING pg_backend_pid()",
        )
        .bind(&id)
        .bind(site.tenant)
        .bind(&new)
        .fetch_one(&mut *tx)
        .await
        .unwrap();
        let make = site.on(app()
            .state
            .categories()
            .create_tag(tag(&id, "North", "north")));
        let commit = async {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
            loop {
                let waits: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                     WHERE datname = current_database() AND $1 = ANY(pg_blocking_pids(pid)))",
                )
                .bind(change)
                .fetch_one(&app().db)
                .await
                .unwrap();
                if waits {
                    break;
                }
                assert!(std::time::Instant::now() < deadline, "the tag never waited");
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
            tx.commit().await.unwrap();
        };
        let (made, ()) = tokio::join!(make, commit);
        let refused = made.expect_err("the type changed").to_string();
        assert!(refused.contains("another tag type"), "{refused}");
        assert_eq!(count_tags(&app().db, site.tenant, &id).await, 0);
        let tag = make_tag(&site, &id, "North", "north").await;
        assert_eq!(stored_tag(tag).await.0, new);
    });
}

// ---------------------------------------------------------------------------
// The upgrade
// ---------------------------------------------------------------------------

/// A database as it was just before the migration of this part, a copy of the
/// template.
async fn before_the_upgrade(label: &str) -> trovato_test_utils::ScratchDb {
    common::migrated_db::scratch_db_migrated_before(label, MIGRATION).await
}

/// A tenant row, a site without the service's roles and domain.
async fn bare_site(pool: &PgPool, name: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO tenant (id, name, machine_name, created) VALUES ($1, $2, $2, 1)")
        .bind(id)
        .bind(name)
        .execute(pool)
        .await
        .expect("a site");
    id
}

async fn bare_category(pool: &PgPool, tenant: Uuid, id: &str, label: &str, owner: Option<&str>) {
    sqlx::query(
        "INSERT INTO category (id, label, description, hierarchy, weight, tenant_id, owner_type, owner_id) \
         VALUES ($1, $2, 'As it was', 1, 7, $3, CASE WHEN $4::text IS NULL THEN NULL ELSE 'group' END, $4)",
    )
    .bind(id)
    .bind(label)
    .bind(tenant)
    .bind(owner)
    .execute(pool)
    .await
    .expect("a category");
}

async fn bare_tag(pool: &PgPool, tenant: Uuid, of: &str, label: &str, slug: &str) -> Uuid {
    let id = Uuid::now_v7();
    let mut seed = common::tags::SeedTag::new(id, of, label);
    seed.slug = Some(slug);
    seed.tenant = tenant;
    common::tags::insert_tag(pool, seed).await;
    id
}

async fn bare_item(pool: &PgPool, tenant: Uuid, stage: Uuid, title: &str, fields: Value) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, tenant_id, item_group_id, stage_id) \
         VALUES ($1, 'page', $2, $3, 1, 1, 1, $4, $5, $1, $6)",
    )
    .bind(id)
    .bind(title)
    .bind(Uuid::nil())
    .bind(fields)
    .bind(tenant)
    .bind(stage)
    .execute(pool)
    .await
    .unwrap_or_else(|e| panic!("an item: {e}"));
    id
}

async fn rows(pool: &PgPool, sql: &str) -> Vec<Value> {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT to_jsonb(q) FROM ({sql}) q"
    )))
    .fetch_all(pool)
    .await
    .unwrap_or_else(|e| panic!("{sql}: {e}"))
}

/// Everything the upgrade may not change, whole.
const UNTOUCHED: &[&str] = &[
    "SELECT * FROM item ORDER BY id",
    "SELECT * FROM item_revision ORDER BY id",
    "SELECT * FROM item_tag_parent ORDER BY tag_id, parent_id",
    "SELECT * FROM item_tag_index ORDER BY 1, 2, 3",
    "SELECT * FROM category_tag ORDER BY id",
    "SELECT * FROM stage_config ORDER BY 1",
    "SELECT * FROM gather_query ORDER BY query_id",
];

/// Every site reads after the upgrade the categories, tags, items, listings and
/// stages it read before: with categories of the main site, a site with tags in
/// one, a site's own category, owned ones and a stage in use.
#[test]
fn the_upgrade_changes_nothing_any_site_reads() {
    // Until its server is gone, the tasks it runs beside the test with it.
    let _one_server = one_server_reads_lenses();
    tokio::runtime::Runtime::new()
        .expect("a runtime")
        .block_on(what_the_sites_read_before_and_after());
}

async fn what_the_sites_read_before_and_after() {
    let install = Install::on(before_the_upgrade("bg57s8_upgrade").await);
    let pool = install.db.pool().clone();
    let (one, two, three) = (
        bare_site(&pool, "one").await,
        bare_site(&pool, "two").await,
        bare_site(&pool, "three").await,
    );
    let main = DEFAULT_TENANT_ID;
    // An operator's own network category, one with no tag, and one the operator
    // renamed; site one's own; owned ones.
    bare_category(&pool, main, "cuisine", "Cuisine", None).await;
    bare_category(&pool, main, "season", "Season", None).await;
    sqlx::query("UPDATE category SET label = 'House topics', weight = 9 WHERE id = 'topics'")
        .execute(&pool)
        .await
        .unwrap();
    bare_category(&pool, one, "ports", "Ports", None).await;
    let club = bare_item(&pool, one, LIVE_STAGE_ID, "Rowers", json!({})).await;
    let main_club = bare_item(&pool, main, LIVE_STAGE_ID, "Cooks", json!({})).await;
    bare_category(&pool, one, "rowers_boats", "Boats", Some(&club.to_string())).await;
    bare_category(
        &pool,
        main,
        "cooks_pans",
        "Pans",
        Some(&main_club.to_string()),
    )
    .await;
    // An owned one of the main site that site two holds a tag in, and one owned by
    // a group of site two that has no tag yet.
    bare_category(&pool, main, "shared_tools", "Tools", Some("9001")).await;
    bare_tag(&pool, two, "shared_tools", "Whisk", "whisk").await;
    let late_club = bare_item(&pool, two, LIVE_STAGE_ID, "Sailors", json!({})).await;
    bare_category(
        &pool,
        main,
        "sailors_sails",
        "Sails",
        Some(&late_club.to_string()),
    )
    .await;

    let mut asia = Uuid::nil();
    for (tenant, name) in [(main, "main"), (one, "one"), (two, "two")] {
        let parent = bare_tag(&pool, tenant, "cuisine", &format!("Asia {name}"), "asia").await;
        let child = bare_tag(&pool, tenant, "cuisine", &format!("Thai {name}"), "thai").await;
        sqlx::query(
            "INSERT INTO item_tag_parent (tag_id, parent_id, tenant_id) VALUES ($1, $2, $3)",
        )
        .bind(child)
        .bind(parent)
        .bind(tenant)
        .execute(&pool)
        .await
        .unwrap();
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(child)
            .bind(json!({ "parent": [parent.to_string()] }))
            .execute(&pool)
            .await
            .unwrap();
        bare_tag(&pool, tenant, "tags", &format!("Quick {name}"), "quick").await;
        bare_item(
            &pool,
            tenant,
            LIVE_STAGE_ID,
            &format!("Curry of {name}"),
            json!({ "field_cuisine": child.to_string() }),
        )
        .await;
        if tenant == main {
            asia = parent;
        }
    }
    bare_tag(&pool, one, "ports", "Genoa", "genoa").await;
    bare_tag(&pool, one, "rowers_boats", "Eight", "eight").await;
    let stage = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO category_tag (id, category_id, label, weight, created, changed) \
         VALUES ($1, 'stages', 'Incoming', 1, 1, 1)",
    )
    .bind(stage)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO stage_config (tag_id, machine_name, visibility, is_default) VALUES ($1, 'incoming', 'internal', false)")
        .bind(stage)
        .execute(&pool)
        .await
        .unwrap();
    for tenant in [main, one] {
        bare_item(&pool, tenant, stage, "A draft", json!({})).await;
    }

    // What the release before answered each site: its own categories and the main
    // site's, but of the owned ones only those it holds something of.
    let old = async |tenant: Uuid| -> Vec<Value> {
        let mut seen: Vec<Value> = sqlx::query_scalar(
            "SELECT to_jsonb(c) - 'tenant_id' FROM category c \
             WHERE c.tenant_id = $1 OR (c.tenant_id = $2 AND (c.owner_id IS NULL \
                OR EXISTS (SELECT 1 FROM item i WHERE i.tenant_id = $1 AND i.category_id = c.id) \
                OR EXISTS (SELECT 1 FROM item g WHERE g.tenant_id = $1 AND g.id::text = c.owner_id)))",
        )
        .bind(tenant)
        .bind(main)
        .fetch_all(&pool)
        .await
        .unwrap();
        seen.sort_by_key(|v| v["id"].to_string());
        seen
    };
    let tags = async |tenant: Uuid| -> BTreeMap<String, Vec<(Uuid, String, Option<String>)>> {
        sqlx::query_as::<_, (Uuid, String, String, Option<String>)>(
            "SELECT id, category_id::text, label::text, slug FROM category_tag_rows \
             WHERE tenant_id = $1 OR category_id = 'stages' ORDER BY category_id, weight, label, id",
        )
        .bind(tenant)
        .fetch_all(&pool)
        .await
        .unwrap()
        .into_iter()
        .fold(BTreeMap::new(), |mut all, (id, of, label, slug)| {
            all.entry(of).or_insert_with(Vec::new).push((id, label, slug));
            all
        })
    };
    let mut before = Vec::new();
    for tenant in [main, one, two, three] {
        before.push((tenant, old(tenant).await, tags(tenant).await));
    }
    let mut untouched = Vec::new();
    for sql in UNTOUCHED {
        untouched.push(rows(&pool, sql).await);
    }

    trovato_kernel::db::run_migrations(&pool)
        .await
        .expect("the upgrade");
    // A site's own copy of the stage it had something in (BG57s9), and the stage it
    // is a copy of: all else reads as it did.
    let copies: Vec<(Uuid, Uuid, Uuid)> =
        sqlx::query_as("SELECT tenant_id, tag_id, copied_from FROM site_stage")
            .fetch_all(&pool)
            .await
            .unwrap();
    let [(of, copy, copied)] = copies[..] else {
        panic!("one site had something in a stage: {copies:?}")
    };
    assert_eq!((of, copied), (one, stage));
    for (sql, was) in UNTOUCHED.iter().zip(&untouched) {
        let now: Vec<Value> = rows(&pool, sql)
            .await
            .into_iter()
            .filter(|row| {
                let id = json!(copy.to_string());
                row["id"] != id && row["tag_id"] != id
            })
            .map(|mut row| {
                // What site one had in the stage is in its copy.
                if row["stage_id"] == json!(copy.to_string()) {
                    assert_eq!(row["tenant_id"], json!(one.to_string()));
                    row["stage_id"] = json!(stage.to_string());
                }
                row
            })
            .collect();
        assert_eq!(&now, was, "{sql}");
    }
    trovato_kernel::models::SiteConfig::mark_installed(&pool)
        .await
        .unwrap();
    let state = install.start().await;
    for (tenant, categories, their_tags) in &before {
        tenant_scope::scope(scope_of(*tenant), async {
            let mut now: Vec<Value> = Vec::new();
            for category in state.categories().list_categories().await.unwrap() {
                let tag_type: String = sqlx::query_scalar(
                    "SELECT tag_type::text FROM category WHERE id = $1 AND tenant_id = $2",
                )
                .bind(&category.id)
                .bind(tenant)
                .fetch_one(&pool)
                .await
                .unwrap();
                now.push(json!({
                    "id": category.id, "label": category.label,
                    "description": category.description, "hierarchy": category.hierarchy,
                    "weight": category.weight, "owner_type": category.owner_type,
                    "owner_id": category.owner_id, "tag_type": tag_type,
                }));
            }
            now.sort_by_key(|v| v["id"].to_string());
            assert_eq!(&now, categories, "the categories of {tenant}");
            for category in categories {
                let id = category["id"].as_str().unwrap();
                let mut listed: Vec<(Uuid, String, Option<String>)> = state
                    .categories()
                    .list_tags(id)
                    .await
                    .unwrap()
                    .into_iter()
                    .map(|t| (t.id, t.label, t.slug))
                    .collect();
                let mut was = their_tags.get(id).cloned().unwrap_or_default();
                if id == "stages" {
                    // A site sees Live and the stages it had something in.
                    listed = state
                        .stage()
                        .list_stages()
                        .await
                        .unwrap()
                        .into_iter()
                        .map(|s| (if s.id == copy { stage } else { s.id }, s.label, None))
                        .collect();
                    was.retain(|(tag, _, _)| *tag == LIVE_STAGE_ID || [main, one].contains(tenant));
                    for tag in &mut was {
                        tag.2 = None;
                    }
                }
                assert_eq!(listed, was, "the tags of {id} on {tenant}");
                for (tag, _, slug) in was {
                    let Some(slug) = slug else { continue };
                    let found = Tag::find_by_slug(&pool, id, &slug).await.unwrap();
                    assert_eq!(found.map(|t| t.id), Some(tag), "{id}/{slug} on {tenant}");
                }
            }
        })
        .await;
    }
    // Site two's tag still hangs under its own parent, not the main site's.
    let below = tenant_scope::scope(scope_of(two), Tag::get_descendants(&pool, asia))
        .await
        .unwrap();
    assert!(below.is_empty(), "another site's tree: {below:?}");
    // And a second run finds nothing to do.
    let stored = rows(&pool, "SELECT * FROM category ORDER BY tenant_id, id").await;
    trovato_kernel::db::run_migrations(&pool).await.unwrap();
    assert_eq!(
        rows(&pool, "SELECT * FROM category ORDER BY tenant_id, id").await,
        stored
    );
}

/// A tag in a category only another site has, which a `config import` without
/// `--site` could make: its site gets a copy of the category, and the tag, its
/// parents and the items that name it stay as they were. Before this migration one
/// site at most has a name, so there is one category to copy. An owner comes along,
/// its own site's or not: without it the category would be everybody's to read.
#[tokio::test(flavor = "multi_thread")]
async fn a_tag_in_another_sites_category_gets_a_copy_of_it() {
    let db = before_the_upgrade("bg57s8_lost").await;
    let pool = db.pool().clone();
    let main = DEFAULT_TENANT_ID;
    let (one, two, three) = (
        bare_site(&pool, "one").await,
        bare_site(&pool, "two").await,
        bare_site(&pool, "three").await,
    );
    // Site one's alone, with tags of the main site and of site three in it.
    bare_category(&pool, one, "ports", "Ports", None).await;
    let parent = bare_tag(&pool, main, "ports", "Coast", "coast").await;
    let lost = bare_tag(&pool, main, "ports", "Adrift", "adrift").await;
    sqlx::query("INSERT INTO item_tag_parent (tag_id, parent_id, tenant_id) VALUES ($1, $2, $3)")
        .bind(lost)
        .bind(parent)
        .bind(main)
        .execute(&pool)
        .await
        .unwrap();
    let named = json!({ "field_port": lost.to_string() });
    bare_item(&pool, main, LIVE_STAGE_ID, "A harbour", named).await;
    bare_tag(&pool, three, "ports", "Of three", "adrift").await;
    // Owned by a group of site two; site three has a tag in it, and site one a tag
    // in one whose owner is its own.
    let club = bare_item(&pool, two, LIVE_STAGE_ID, "Sailors", json!({})).await;
    bare_category(&pool, two, "sails", "Sails", Some(&club.to_string())).await;
    bare_tag(&pool, three, "sails", "Jib", "jib").await;
    let ours = bare_item(&pool, one, LIVE_STAGE_ID, "Rowers", json!({})).await;
    bare_category(&pool, two, "oars", "Oars", Some(&ours.to_string())).await;
    bare_tag(&pool, one, "oars", "Scull", "scull").await;

    let mut untouched = Vec::new();
    for sql in UNTOUCHED {
        untouched.push(rows(&pool, sql).await);
    }
    trovato_kernel::db::run_migrations(&pool)
        .await
        .expect("the upgrade goes through");
    for (sql, was) in UNTOUCHED.iter().zip(&untouched) {
        assert_eq!(&rows(&pool, sql).await, was, "{sql}");
    }
    let site = |name: &str, label: &str| (name.to_string(), label.to_string());
    assert_eq!(
        rows_of(&pool, "ports").await,
        [
            site("default", "Ports"),
            site("one", "Ports"),
            site("three", "Ports")
        ]
    );
    let copies: Vec<Value> = sqlx::query_scalar(
        "SELECT DISTINCT to_jsonb(c) - 'tenant_id' FROM category c WHERE id = 'ports'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(copies.len(), 1, "a copy differs: {copies:?}");
    let owner = async |tenant: Uuid, id: &str| -> Option<(Option<String>, Option<String>)> {
        sqlx::query_as("SELECT owner_type, owner_id FROM category WHERE tenant_id = $1 AND id = $2")
            .bind(tenant)
            .bind(id)
            .fetch_optional(&pool)
            .await
            .unwrap()
    };
    let group = |id: Uuid| Some((Some("group".to_string()), Some(id.to_string())));
    assert_eq!(owner(two, "sails").await, group(club), "its own is kept");
    assert_eq!(owner(three, "sails").await, group(club), "kept on the copy");
    assert_eq!(owner(main, "sails").await, None, "nobody asked for it");
    assert_eq!(owner(one, "oars").await, group(ours));
    // The tag's own site lists it, with its slug and its parent.
    tenant_scope::scope(scope_of(main), async {
        let found = Tag::find_by_slug(&pool, "ports", "adrift").await.unwrap();
        assert_eq!(found.map(|t| t.id), Some(lost));
        let above = Tag::get_parents(&pool, lost).await.unwrap();
        assert_eq!(above.iter().map(|t| t.id).collect::<Vec<_>>(), [parent]);
    })
    .await;
}

/// The two statements every tag page and tag list run read an index alone.
#[test]
fn a_sites_tags_are_read_from_an_index() {
    run_test(async {
        let site = seed_site("s8ix").await;
        make_tag(&site, "tags", "One", "one").await;
        let mut conn = app().db.acquire().await.unwrap();
        sqlx::query("SET enable_seqscan = off")
            .execute(&mut *conn)
            .await
            .unwrap();
        for (what, sql) in [
            (
                "idx_item_tag_order",
                "SELECT id FROM category_tag_rows WHERE category_id = 'tags' \
                 AND (tenant_id = $1 OR category_id = 'stages')",
            ),
            (
                "idx_item_tag_slug",
                "SELECT id FROM category_tag_rows WHERE category_id = 'tags' AND slug = 'one' \
                 AND (tenant_id = $1 OR category_id = 'stages')",
            ),
        ] {
            let plan: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "EXPLAIN {}",
                sql.replace("$1", &format!("'{}'", site.tenant))
            )))
            .fetch_all(&mut *conn)
            .await
            .unwrap();
            let plan = plan.join("\n");
            assert!(plan.contains("idx_item_tag_"), "{what}: {plan}");
            assert!(!plan.contains("Seq Scan on item"), "{what}: {plan}");
        }
        sqlx::query("RESET enable_seqscan")
            .execute(&mut *conn)
            .await
            .unwrap();
    });
}
