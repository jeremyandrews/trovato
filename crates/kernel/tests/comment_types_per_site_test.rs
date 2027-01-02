#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A content type names a comment type of its own site (BG11 part 10 on hosted
//! tenancy part S5): each site changes the comment types it has for itself
//! alone, and a new site, an adopted template, a config import, a type put back
//! as shipped and a deletion leave no content type naming one its site lacks.
//!
//! One `host` mode app on a scratch database of this file's own. Requires
//! Postgres and Redis.

mod common;

use std::path::Path;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, extract_cookies, form_fields, run_test};
use serde_json::{Map, Value, json};
use trovato_kernel::config_storage::DirectConfigStorage;
use trovato_kernel::config_storage::yaml as config_yaml;
use trovato_kernel::content::comment_kind::NewComment;
use trovato_kernel::content::field_limits::FieldLimits;
use trovato_kernel::file::FileStorage;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItem, ItemType, User};
use trovato_kernel::services::data_export::ArchiveWorker;
use trovato_kernel::services::{site_templates, tenant_service};
use trovato_kernel::tap::{RequestServices, UserContext};
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg11p10-test.invalid";
const BASE_DOMAIN: &str = "bg11p10-test.invalid";
const PASSWORD: &str = "test-password-123";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let db = common::migrated_db::migrated_scratch_db("bg11p10_app").await;
                let url = db.url();
                db.drop_at_exit();
                TestApp::with_rate_limits(move |config| {
                    config.database_url = url;
                    config.database_max_connections = 10;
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

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

/// A type name no other test uses.
fn type_name(what: &str) -> String {
    format!("{what}_{}", suffix())
}

struct Site {
    host: String,
    tenant: Uuid,
    machine: String,
    owner: Uuid,
}

impl Site {
    fn main() -> Self {
        Self {
            host: NETWORK_HOST.to_string(),
            tenant: DEFAULT_TENANT_ID,
            machine: "default".to_string(),
            owner: Uuid::nil(),
        }
    }

    /// `work` as a request to this site does it.
    async fn on<T>(&self, work: impl Future<Output = T>) -> T {
        let scope = Scope {
            tenant: self.tenant,
            network_host: self.tenant == DEFAULT_TENANT_ID,
        };
        tenant_scope::scope(scope, work).await
    }

    /// The fields the site's type `name` has; `None` when it has no such type.
    async fn fields_of(&self, name: &str) -> Option<Vec<String>> {
        let found = self.on(ItemType::find_by_type(&app().db, name)).await;
        found.expect("look the type up").map(|t| {
            let fields = t.settings["fields"].as_array().cloned().unwrap_or_default();
            let names = fields.iter().filter_map(|f| f["field_name"].as_str());
            names.map(str::to_string).collect()
        })
    }

    /// Comment on a new item of `host_type` with `fields`: the comment's type and
    /// the fields it holds.
    async fn comment(&self, host_type: &str, fields: Value) -> anyhow::Result<(String, Value)> {
        let who = UserContext::administrator(self.owner, vec!["administer site".to_string()]);
        self.on(async {
            let items = app().state.items();
            let host = items
                .create(
                    CreateItem {
                        item_type: host_type.to_string(),
                        title: "Spoken about".to_string(),
                        author_id: self.owner,
                        status: Some(1),
                        promote: None,
                        sticky: None,
                        fields: Some(json!({})),
                        stage_id: Some(LIVE_STAGE_ID),
                        language: Some("en".to_string()),
                        log: None,
                    },
                    &who,
                )
                .await?;
            let new = NewComment {
                host_id: host.id,
                parent_id: None,
                subject: None,
                body: Some("said here".to_string()),
                body_format: None,
            };
            let extra: Map<String, Value> = fields.as_object().cloned().unwrap_or_default();
            let made = app()
                .state
                .items()
                .post_comment(new, Some(extra), None, None, &who)
                .await?;
            let row: (String, Value) =
                sqlx::query_as("SELECT type, fields FROM item WHERE id = $1 AND tenant_id = $2")
                    .bind(made.comment.id)
                    .bind(self.tenant)
                    .fetch_one(&app().db)
                    .await?;
            Ok(row)
        })
        .await
    }

    async fn import(&self, dir: &Path) -> anyhow::Result<()> {
        let storage = DirectConfigStorage::new(app().db.clone());
        self.on(config_yaml::import_config(&storage, &app().db, dir, false))
            .await?;
        app().state.content_types().reload_from_db().await
    }

    /// A directory holding only this site's files of the types `names`.
    async fn files_of(&self, names: &[&str]) -> tempfile::TempDir {
        let whole = tempfile::tempdir().unwrap();
        let storage = DirectConfigStorage::new(app().db.clone());
        self.on(config_yaml::export_config(
            &storage,
            &app().db,
            whole.path(),
            false,
        ))
        .await
        .unwrap_or_else(|e| panic!("export {}: {e:#}", self.machine));
        let some = tempfile::tempdir().unwrap();
        for name in names {
            let file = format!("item_type.{name}.yml");
            std::fs::copy(whole.path().join(&file), some.path().join(&file))
                .unwrap_or_else(|e| panic!("{} exported no {file}: {e}", self.machine));
        }
        some
    }
}

/// A site made through the production service, which gives it its copies.
async fn seed_site(label: &str) -> Site {
    let app = app();
    app.ensure_plugin_enabled("trovato_comments").await;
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
    app.state.content_types().reload_from_db().await.unwrap();
    Site {
        host,
        tenant: created.tenant.id,
        machine,
        owner: created.owner_id,
    }
}

/// On the main site, a comment type with a mood and a content type whose
/// comments are of it: their names, the comment type's sorting after.
async fn templates() -> (String, String) {
    let (hosts, comments) = (type_name("lecture"), type_name("review"));
    let types = app().state.content_types();
    types
        .create_comment_type(&comments, "Review", None)
        .await
        .expect("a comment type");
    types
        .add_field(&comments, "mood", "Mood", "text")
        .await
        .expect("its field");
    types
        .create(
            &hosts,
            "Lecture",
            None,
            json!({ "fields": [], "comment_mode": "open", "comment_type": comments }),
        )
        .await
        .expect("a content type");
    (hosts, comments)
}

/// The owner of a site, signed in there.
struct Browser {
    host: String,
    ip: String,
    cookies: String,
}

impl Browser {
    async fn owner_of(site: &Site) -> Self {
        Self::signed_in(site, "owner").await
    }

    /// An administrator of the network, on its host.
    async fn administrator() -> Self {
        let name = type_name("boss");
        app()
            .create_test_admin(&name, PASSWORD, &format!("{name}@{BASE_DOMAIN}"))
            .await;
        Self::signed_in(&Site::main(), &name).await
    }

    /// Somebody who is not signed in.
    fn visitor_of(site: &Site) -> Self {
        Self {
            host: site.host.clone(),
            ip: common::test_ip_for(&Uuid::now_v7().to_string()),
            cookies: String::new(),
        }
    }

    async fn signed_in(site: &Site, name: &str) -> Self {
        let mut browser = Self::visitor_of(site);
        let login = Request::post("/user/login/json")
            .header(header::HOST, &site.host)
            .header("content-type", "application/json")
            .header("x-forwarded-for", &browser.ip)
            .body(Body::from(
                json!({ "username": name, "password": PASSWORD }).to_string(),
            ))
            .unwrap();
        let response = app().request(login).await;
        assert_eq!(response.status(), StatusCode::OK, "sign {name} in");
        browser.cookies = extract_cookies(&response);
        browser
    }

    async fn send(
        &self,
        request: axum::http::request::Builder,
        body: String,
    ) -> (StatusCode, String) {
        let request = request
            .header(header::HOST, &self.host)
            .header("x-forwarded-for", &self.ip)
            .header("accept", "text/html")
            .body(Body::from(body))
            .unwrap();
        let response = app().request_with_cookies(request, &self.cookies).await;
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
        body.replace("&#x2F;", "/")
    }

    /// Post the form `form` of the page `path` to `to` with `fields`.
    async fn submit(&self, path: &str, form: &str, to: &str, fields: &str) -> (StatusCode, String) {
        let mut body = form_fields(&self.page(path).await, form);
        body.push('&');
        body.push_str(fields);
        self.send(
            Request::post(to).header("content-type", "application/x-www-form-urlencoded"),
            body,
        )
        .await
    }
}

/// A new site is given the comment types with the content types that name them,
/// and a comment there has the field.
#[test]
fn a_new_site_has_the_comment_types_its_content_types_name() {
    run_test(async {
        let (hosts, comments) = templates().await;
        let site = seed_site("p10new").await;
        let mood = |fields: Option<Vec<String>>| fields.unwrap().contains(&"mood".to_string());
        assert!(mood(site.fields_of(&comments).await));
        let (of, held) = site
            .comment(&hosts, json!({ "mood": "glad" }))
            .await
            .expect("a comment");
        assert_eq!((of, &held["mood"]), (comments.clone(), &json!("glad")));

        // The main site's later field is not the site's.
        let types = app().state.content_types();
        types
            .add_field(&comments, "place", "Place", "text")
            .await
            .unwrap();
        let place = Some("place".to_string());
        assert!(Site::main().fields_of(&comments).await.unwrap().last() == place.as_ref());
        assert!(site.fields_of(&comments).await.unwrap().last() != place.as_ref());
        let refused = site.comment(&hosts, json!({ "place": "here" })).await;
        assert!(refused.is_err(), "a field the site's type has not");
    });
}

/// A site that adopts a content type is given the comment type it names; where
/// the site has a type of that name which is none, nothing is changed.
#[test]
fn an_adopted_content_type_brings_its_comment_type() {
    run_test(async {
        let (early, taken) = (seed_site("p10early").await, seed_site("p10taken").await);
        let (hosts, comments) = templates().await;
        assert_eq!(early.fields_of(&comments).await, None);
        site_templates::adopt(&app().db, &early.machine, "item_type", &hosts, false)
            .await
            .expect("adopt the content type");
        let types = app().state.content_types();
        types.reload_from_db().await.unwrap();
        let (of, _) = early
            .comment(&hosts, json!({ "mood": "glad" }))
            .await
            .expect("a comment");
        assert_eq!(of, comments);

        taken
            .on(types.create(&comments, "Mine", None, json!({ "fields": [] })))
            .await
            .expect("the site's own content type of the name");
        let refused = site_templates::adopt(&app().db, &taken.machine, "item_type", &hosts, false)
            .await
            .expect_err("a comment type that is none");
        assert!(format!("{refused:#}").contains(&comments), "{refused:#}");
        assert_eq!(taken.fields_of(&hosts).await, None);
    });
}

/// The owner of a site gives its comments a field, on its own copy of the
/// kernel's comment type: no other site's comments have it. They make no comment
/// type, and put theirs back as shipped with every comment keeping its value.
#[test]
fn a_site_changes_its_comment_types_for_itself() {
    run_test(async {
        let (site, other) = (seed_site("p10own").await, seed_site("p10oth").await);
        let owner = Browser::owner_of(&site).await;
        let types = owner.page("/admin/structure/types").await;
        assert!(types.contains("/admin/structure/types/comment/fields"));
        assert!(!types.contains("kind=comment"), "a link to nothing");
        assert!(!types.contains("Changed on this site"), "{types}");
        let add = "/admin/structure/types/add";
        let (status, _) = owner.get(&format!("{add}?kind=comment")).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let named = format!("kind=comment&label=Mine&machine_name={}", type_name("mine"));
        let (status, _) = owner.submit(add, "content_type_form", add, &named).await;
        assert_eq!(status, StatusCode::NOT_FOUND);

        let fields = "/admin/structure/types/comment/fields";
        let (status, html) = owner
            .submit(
                fields,
                "manage_fields_comment",
                &format!("{fields}/add"),
                "label=Mood&name=mood&field_type=text",
            )
            .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{html}");
        assert_eq!(
            site.fields_of("comment").await.unwrap(),
            ["body", "parent", "tombstone", "mood"]
        );
        for untouched in [&other, &Site::main()] {
            assert_eq!(
                untouched.fields_of("comment").await.unwrap(),
                ["body", "parent", "tombstone"],
                "{}",
                untouched.machine
            );
        }
        let types = owner.page("/admin/structure/types").await;
        assert!(types.contains("Changed on this site"), "{types}");

        let open = type_name("open");
        for site in [&site, &other] {
            let settings = json!({ "fields": [], "comment_mode": "open" });
            site.on(app()
                .state
                .content_types()
                .create(&open, "Open", None, settings))
                .await
                .expect("a content type of the site's own");
        }
        let (_, held) = site
            .comment(&open, json!({ "mood": "glad" }))
            .await
            .expect("a comment with the site's field");
        assert_eq!(held["mood"], json!("glad"));
        assert!(
            other
                .comment(&open, json!({ "mood": "glad" }))
                .await
                .is_err()
        );

        let restore = "/admin/structure/types/comment/restore";
        let asked = owner.page(restore).await;
        assert!(asked.contains("Put this comment type back"), "{asked}");
        assert!(
            asked.contains("<li>Mood</li>"),
            "the field that goes: {asked}"
        );
        let (status, html) = owner
            .submit(restore, "type_restore_form", restore, "")
            .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{html}");
        assert_eq!(
            site.fields_of("comment").await.unwrap(),
            ["body", "parent", "tombstone"]
        );
        let kept: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM item WHERE tenant_id = $1 AND fields ->> 'mood' = 'glad'",
        )
        .bind(site.tenant)
        .fetch_one(&app().db)
        .await
        .unwrap();
        assert_eq!(kept, 1, "the comment keeps what it holds");
    });
}

/// A content type names no comment type of another site or of the main site
/// alone: not when it is saved, not in its form and not when it is imported.
#[test]
fn a_content_type_names_a_comment_type_of_its_own_site() {
    run_test(async {
        let site = seed_site("p10name").await;
        let (hosts, comments) = templates().await;
        let given = seed_site("p10given").await;
        let types = app().state.content_types();
        let settings = json!({ "fields": [], "comment_type": comments });
        let mine = type_name("mine");
        let refused = site
            .on(types.create(&mine, "Mine", None, settings.clone()))
            .await
            .expect_err("a comment type the site has not");
        assert!(refused.to_string().contains(&comments), "{refused}");
        given
            .on(types.create(&mine, "Mine", None, settings))
            .await
            .expect("the site that has it names it");

        let owner = Browser::owner_of(&site).await;
        let add = "/admin/structure/types/add";
        assert!(!owner.page(add).await.contains(&comments));
        let form = format!("label=Mine&machine_name={mine}&comment_type={comments}");
        let (status, html) = owner.submit(add, "content_type_form", add, &form).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(html.contains("comment type"), "{html}");
        assert_eq!(site.fields_of(&mine).await, None);

        // A file of the content type alone, and one with the comment type, which
        // a site does not make either: refused whole, naming the comment type.
        for names in [&[hosts.as_str()][..], &[hosts.as_str(), &comments]] {
            let files = Site::main().files_of(names).await;
            let refused = site.import(files.path()).await.expect_err("an import");
            assert!(format!("{refused:#}").contains(&comments), "{refused:#}");
            for name in names {
                assert_eq!(site.fields_of(name).await, None, "{name}");
            }
        }
        // Where the site has the comment type, both arrive.
        given
            .on(types.add_field(&comments, "place", "Place", "text"))
            .await
            .unwrap();
        let files = given.files_of(&[&hosts, &comments]).await;
        site_templates::adopt(&app().db, &site.machine, "item_type", &comments, false)
            .await
            .expect("adopt the comment type");
        site.import(files.path()).await.expect("an import");
        let (of, held) = site
            .comment(&hosts, json!({ "place": "here" }))
            .await
            .expect("a comment");
        assert_eq!((of, &held["place"]), (comments, &json!("here")));
    });
}

/// A comment type goes only when no content type of its site names it.
#[test]
fn a_comment_type_that_is_named_is_not_deleted() {
    run_test(async {
        let (hosts, comments) = templates().await;
        let site = seed_site("p10del").await;
        for site in [&site, &Site::main()] {
            let refused = site
                .on(ItemType::delete(&app().db, &comments))
                .await
                .expect_err("a comment type that is named");
            assert!(format!("{refused:#}").contains(&hosts), "{refused:#}");
            assert!(site.fields_of(&comments).await.is_some());
        }
        // The main site's own names are the main site's: the copies stay.
        let deleted = async |site: &Site, name: &str| {
            site.on(ItemType::delete(&app().db, name)).await.unwrap()
        };
        assert!(deleted(&Site::main(), &hosts).await);
        assert!(deleted(&Site::main(), &comments).await);
        app().state.content_types().reload_from_db().await.unwrap();
        let (of, _) = site.comment(&hosts, json!({})).await.expect("a comment");
        assert_eq!(of, comments);
    });
}

/// Remove the items and every row of `types`, and the site `tenant` with all that is
/// on it, when the test ends.
fn forget_all(tenant: Option<Uuid>, types: &[&str]) {
    let types: Vec<String> = types.iter().map(|t| (*t).to_string()).collect();
    common::defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM item WHERE type = ANY($1) AND host_id IS NOT NULL",
            "DELETE FROM item WHERE type = ANY($1)",
        ] {
            let _ = sqlx::query(sql).bind(&types).execute(&app().db).await;
        }
        for sql in [
            "DELETE FROM site_item_type WHERE type = ANY($1)",
            "DELETE FROM item_type WHERE type = ANY($1)",
        ] {
            let _ = take_from_types(sql, &types).await;
        }
        if let Some(tenant) = tenant {
            delete_site(tenant).await;
        }
    });
}

/// Run `sql`, which takes the types `names` away, after the sites being made: as the
/// production deletion waits for them, since each is given a copy of what it read.
async fn take_from_types(sql: &'static str, names: &[String]) -> sqlx::Result<()> {
    let mut tx = app().db.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(96, 2)")
        .execute(&mut *tx)
        .await?;
    sqlx::query(sql).bind(names).execute(&mut *tx).await?;
    tx.commit().await
}

async fn delete_site(tenant: Uuid) {
    for sql in common::own_site::SITE_ROWS {
        let _ = sqlx::query(*sql).bind(tenant).execute(&app().db).await;
    }
}

/// A name a site's comment type used for links stays a link's on that site: its copy
/// does not become the template or the shipped type again where the name is another
/// field, and the type every site reads gets no such field either. Another site's own
/// copy may have one, until the shared type uses the name for links. A template is the
/// main site's own: neither it nor a site's type minds the names of the other. The
/// names go with the site.
#[test]
fn a_name_a_site_used_for_links_stops_a_type_that_has_another_field_there() {
    const SAYS: &str = "The name mood was used for links on this comment type.";
    run_test(async {
        let site = seed_site("p10held").await;
        forget_all(Some(site.tenant), &[]);
        let other = seed_site("p10free").await;
        forget_all(Some(other.tenant), &[]);
        let (hosts, comments) = templates().await;
        let shipped = type_name("shipped");
        forget_all(None, &[&comments, &hosts, &shipped]);
        for machine in [&site.machine, &other.machine] {
            site_templates::adopt(&app().db, machine, "item_type", &hosts, false)
                .await
                .expect("adopt the content type");
        }
        let types = app().state.content_types();
        types.reload_from_db().await.unwrap();
        // The site's mood was a link once: no comment holds one.
        let linked = async |name: &str| {
            site.on(async {
                types.delete_field(name, "mood").await.expect("delete");
                types
                    .add_field(name, "mood", "Mood", "link")
                    .await
                    .expect("a link");
                types.delete_field(name, "mood").await.expect("delete");
            })
            .await;
        };
        linked(&comments).await;
        let mut taken = Vec::new();
        let adopted =
            site_templates::adopt(&app().db, &site.machine, "item_type", &comments, true).await;
        if !adopted.is_err_and(|e| format!("{e:#}").contains(SAYS)) {
            taken.push("the template");
        }

        // A type every site reads, whose mood is a text: the site's own copy put
        // back as it is shipped, or deleted.
        let mut settings = trovato_kernel::content::comment_fields::base_settings();
        let mood = json!({ "field_name": "mood", "field_type": { "Text": { "max_length": null } },
                           "label": "Mood", "required": false, "cardinality": 1, "settings": {} });
        settings["fields"].as_array_mut().unwrap().push(mood);
        ItemType::upsert(
            &app().db,
            trovato_kernel::models::item_type::CreateItemType {
                type_name: shipped.clone(),
                label: "Shipped".to_string(),
                description: None,
                has_title: Some(true),
                title_label: Some("Subject".to_string()),
                plugin: "core".to_string(),
                settings: Some(settings),
                kind: "comment".to_string(),
            },
        )
        .await
        .expect("a type every site reads");
        types.reload_from_db().await.unwrap();
        linked(&shipped).await;
        let restored = site.on(types.restore(&shipped)).await;
        if !restored.is_err_and(|e| format!("{e:#}").contains(SAYS)) {
            taken.push("the shipped type");
            linked(&shipped).await;
        }
        let deleted = site.on(ItemType::delete(&app().db, &shipped)).await;
        if !deleted.is_err_and(|e| format!("{e:#}").contains(SAYS)) {
            taken.push("the copy deleted");
        }
        // What every site reads is read by every site, whatever it says now.
        types
            .update_field(&shipped, "mood", "Moods", false, 1)
            .await
            .expect("a text it had stays one");
        site.on(async {
            for name in ["was", "about"] {
                types
                    .add_field(&shipped, name, "Was", "link")
                    .await
                    .unwrap();
            }
        })
        .await;
        // The row every site reads.
        let give = async |name: &str, kind: Value| {
            sqlx::query(
                "UPDATE item_type SET settings = jsonb_set(settings, '{fields}', \
                 settings -> 'fields' || $2) WHERE type = $1",
            )
            .bind(&shipped)
            .bind(json!([{ "field_name": name, "field_type": kind, "label": name }]))
            .execute(&app().db)
            .await
        };
        let shared = give("was", json!("Integer")).await;
        if !shared.is_err_and(|e| e.to_string().contains("The name was was used for links")) {
            taken.push("the type of every site");
        }
        // Another site's copy is its own, and minds the names of the shared type.
        give("about", json!("Link")).await.expect("a link for all");
        types.reload_from_db().await.unwrap();
        let about = other
            .on(async {
                for name in ["was", "about"] {
                    if name == "about" {
                        types.delete_field(&shipped, name).await.expect("delete");
                    }
                    let added = types.add_field(&shipped, name, "Other", "integer").await;
                    if name == "about" {
                        return added;
                    }
                    added.expect("no name of this site's");
                }
                unreachable!("the last name returns")
            })
            .await;
        if !about.is_err_and(|e| e.to_string().contains("The name about was used for links")) {
            taken.push("a name of the shared type");
        }
        // The template is the main site's.
        types.delete_field(&comments, "mood").await.expect("delete");
        for (name, kind) in [("mood", "integer"), ("about", "link")] {
            if types.add_field(&comments, name, name, kind).await.is_err() {
                taken.push("a field of the template");
            }
        }
        let own = other
            .on(types.add_field(&comments, "about", "About", "text"))
            .await;
        if own.is_err() {
            taken.push("a site minds the names of a template");
        }
        assert!(taken.is_empty(), "{taken:?}");

        delete_site(site.tenant).await;
        give("was", json!("Integer"))
            .await
            .expect("the names went with the site");
    });
}

/// Whose names a row's are follows who reads it: a template's are the main site's, a
/// catalogue type's everybody's, whichever it was before. A field is a link however its
/// type is written. A site that reads no type of the name any more has no names left,
/// whoever else has a type of it.
#[test]
fn the_names_of_links_are_those_of_whoever_reads_the_type() {
    run_test(async {
        let db = &app().db;
        let one = seed_site("p10reads").await;
        let name = type_name("reads");
        forget_all(Some(one.tenant), &[&name]);
        let field = |name: &str, kind: Value| json!({ "field_name": name, "field_type": kind });
        let link = |name: &str| json!({ "fields": [field(name, json!({ "Link": null }))] });
        let names = async || -> Vec<(Option<Uuid>, String)> {
            sqlx::query_as(
                "SELECT tenant_id, field FROM comment_link_name WHERE type = $1 \
                 AND (tenant_id IS NULL OR tenant_id = ANY($2)) \
                 ORDER BY field, tenant_id NULLS FIRST",
            )
            .bind(&name)
            // A site another test makes meanwhile copies the template.
            .bind([one.tenant, DEFAULT_TENANT_ID])
            .fetch_all(db)
            .await
            .unwrap()
        };
        let set = async |template: bool, settings: Value| {
            sqlx::query("UPDATE item_type SET template = $2, settings = $3 WHERE type = $1")
                .bind(&name)
                .bind(template)
                .bind(settings)
                .execute(db)
                .await
        };
        let copy = async |settings: Value| {
            sqlx::query(
                "INSERT INTO site_item_type (tenant_id, type, label, plugin, settings, kind) \
                 VALUES ($1, $2, $2, 'core', $3, 'comment')",
            )
            .bind(one.tenant)
            .bind(&name)
            .bind(settings)
            .execute(db)
            .await
        };
        let main = Some(DEFAULT_TENANT_ID);
        let of = |names: &[(Option<Uuid>, &str)]| -> Vec<(Option<Uuid>, String)> {
            names.iter().map(|(s, n)| (*s, (*n).to_string())).collect()
        };
        sqlx::query(
            "INSERT INTO item_type (type, label, plugin, settings, kind, template) \
             VALUES ($1, $1, 'core', $2, 'comment', TRUE)",
        )
        .bind(&name)
        .bind(link("a"))
        .execute(db)
        .await
        .unwrap();
        assert_eq!(names().await, of(&[(main, "a")]));
        let refused = set(true, json!({ "fields": [field("a", json!("Integer"))] })).await;
        assert!(refused.is_err(), "the main site's own name");

        copy(json!({ "fields": [field("a", json!("Integer")), field("b", json!("Link"))] }))
            .await
            .expect("no name of this site's");
        assert_eq!(names().await, of(&[(main, "a"), (Some(one.tenant), "b")]));
        set(true, json!({ "fields": [field("b", json!("Integer"))] }))
            .await
            .expect("a site's name is no matter of the main site's");
        // Read by every site now, and then by the main site alone again.
        set(false, link("c")).await.expect("a catalogue type");
        let all = [(main, "a"), (Some(one.tenant), "b"), (None, "c")];
        assert_eq!(names().await, of(&all));
        let refused = set(false, json!({ "fields": [field("b", json!("Integer"))] })).await;
        assert!(refused.is_err(), "a name of a site that may read it");
        set(true, link("d")).await.expect("a template again");
        let all = [
            (main, "a"),
            (Some(one.tenant), "b"),
            (None, "c"),
            (main, "d"),
        ];
        assert_eq!(names().await, of(&all));

        let go = async |sql: &'static str| {
            take_from_types(sql, std::slice::from_ref(&name))
                .await
                .unwrap();
        };
        go("DELETE FROM site_item_type WHERE type = ANY($1)").await;
        assert_eq!(names().await, of(&[(main, "a"), (None, "c"), (main, "d")]));
        copy(link("b")).await.expect("a copy again");
        go("DELETE FROM item_type WHERE type = ANY($1)").await;
        assert_eq!(names().await, of(&[(Some(one.tenant), "b"), (None, "c")]));
        go("DELETE FROM site_item_type WHERE type = ANY($1)").await;
        assert!(names().await.is_empty());
        let path: Option<Vec<String>> = sqlx::query_scalar(
            "SELECT proconfig FROM pg_proc WHERE proname = 'comment_link_names'",
        )
        .fetch_one(db)
        .await
        .unwrap();
        assert!(path.is_some_and(|p| p[0].starts_with("search_path=")));
    });
}

/// A type opened for a write holds off the deletion of sites until it is written, so
/// that neither waits for a row the other has.
#[test]
fn a_type_opened_for_a_write_holds_off_the_deletion_of_sites() {
    run_test(async {
        let (_, comments) = templates().await;
        forget_all(None, &[&comments]);
        let mut write = app().db.begin().await.unwrap();
        Site::main()
            .on(ItemType::open_for_write(&mut write, &comments))
            .await
            .unwrap()
            .expect("the type");
        let holds: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE pid = pg_backend_pid() \
             AND locktype = 'advisory' AND classid = 96 AND objid = 1 AND mode = 'ShareLock')",
        )
        .fetch_one(&mut *write)
        .await
        .unwrap();
        assert!(holds);
    });
}

/// The names of the links there are when the migration runs are remembered, whatever
/// the types look like: no row stops it, and what a type is stays saved as it is.
#[test]
fn an_upgrade_remembers_the_links_comment_types_have() {
    run_test(async {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
        let all = sqlx::migrate::Migrator::new(dir.as_path()).await.unwrap();
        let names = all
            .migrations
            .iter()
            .find(|m| m.description == "comment link names")
            .expect("the migration")
            .version;
        let mut before = sqlx::migrate::Migrator::new(dir.as_path()).await.unwrap();
        before.migrations = before
            .migrations
            .iter()
            .filter(|m| m.version < names)
            .cloned()
            .collect();
        let scratch = trovato_test_utils::ScratchDb::create("bg11p10_names").await;
        let pool = scratch.pool();
        before.run(pool).await.expect("the migrations before it");
        let field = |name: &str, kind: &str| json!({ "field_name": name, "field_type": kind });
        // No name of a field, and nothing an index would hold.
        let noise = |n: usize| -> String {
            std::iter::repeat_with(|| Uuid::new_v4().simple().to_string())
                .take(n / 32)
                .collect()
        };
        // A site's own link beside a text every site reads, and the other way round.
        for (name, settings, own) in [
            (
                "b10mixed",
                json!({ "fields": [field("a", "TextLong"), field("b", "Link")] }),
                Some(json!({ "fields": [field("a", "Link"), field("b", "TextLong")] })),
            ),
            (
                "b10odd",
                json!({ "fields": ["x", 1, null, { "field_type": "Link" }] }),
                Some(json!([1])),
            ),
            ("b10none", json!({ "fields": "none" }), None),
            (
                "b10long",
                json!({ "fields": [field(&noise(9000), "Link")] }),
                None,
            ),
        ] {
            sqlx::query(
                "INSERT INTO item_type (type, label, plugin, settings, kind) \
                 VALUES ($1, $1, 'core', $2, 'comment')",
            )
            .bind(name)
            .bind(settings)
            .execute(pool)
            .await
            .unwrap();
            if let Some(own) = own {
                sqlx::query(
                    "INSERT INTO site_item_type (tenant_id, type, label, plugin, settings, kind) \
                     VALUES ($1, $2, $2, 'core', $3, 'comment')",
                )
                .bind(DEFAULT_TENANT_ID)
                .bind(name)
                .bind(own)
                .execute(pool)
                .await
                .unwrap();
            }
        }
        // A comment of the kernel's own type, which no field gives a link: what a
        // plugin or a tool left in it, now and in a past version.
        let host = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, created, changed) \
             SELECT $1, type, 'Host', $2, 1, 1 FROM item_type WHERE kind = 'content' LIMIT 1",
        )
        .bind(host)
        .bind(Uuid::nil())
        .execute(pool)
        .await
        .unwrap();
        let comment = common::comments::Seed::new(host, Uuid::nil(), "said")
            .store(pool)
            .await;
        let link = json!({ "target_item": host });
        sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(comment)
            .bind(
                json!({ "loose": link, "many": [1, link], "plain": "target_item",
                          "none": { "target_item": null }, noise(9000): link }),
            )
            .execute(pool)
            .await
            .unwrap();
        for past in [
            json!({ "past": link, "body": link }),
            json!(["target_item"]),
        ] {
            sqlx::query(
                "INSERT INTO item_revision (id, item_id, author_id, title, status, fields, \
                 created) VALUES ($1, $2, $3, 'x', 1, $4, 1)",
            )
            .bind(Uuid::now_v7())
            .bind(comment)
            .bind(Uuid::nil())
            .bind(past)
            .execute(pool)
            .await
            .unwrap();
        }
        all.run(pool).await.expect("the migration");
        let left: Vec<(Option<Uuid>, String)> = sqlx::query_as(
            "SELECT tenant_id, field FROM comment_link_name WHERE type = 'comment' ORDER BY field",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        let main = Some(DEFAULT_TENANT_ID);
        let names = ["loose", "many", "past"].map(|name| (main, name.to_string()));
        assert_eq!(left, names);
        let kept: Vec<(Option<Uuid>, String)> = sqlx::query_as(
            "SELECT tenant_id, field FROM comment_link_name WHERE type = 'b10mixed' ORDER BY field",
        )
        .fetch_all(pool)
        .await
        .unwrap();
        assert_eq!(
            kept,
            [
                (Some(DEFAULT_TENANT_ID), "a".to_string()),
                (None, "b".to_string())
            ]
        );
        for sql in [
            "UPDATE item_type SET settings = settings || '{\"x\": 1}' WHERE kind = 'comment' \
             AND jsonb_typeof(settings) = 'object'",
            "UPDATE site_item_type SET settings = settings, label = 'Again' WHERE kind = 'comment'",
        ] {
            sqlx::query(sql).execute(pool).await.expect(sql);
        }
    });
}

/// Limit `field` of the site's own copy of `comments`, to view and to edit.
async fn limit(site: &Site, comments: &str, field: &str) {
    let both = FieldLimits {
        view: true,
        edit: true,
    };
    site.on(app()
        .state
        .content_types()
        .set_field_limits(comments, &[(field.to_string(), both)]))
        .await
        .expect("limit the field");
}

/// Each site limits the fields of its own copy: what one keeps from a visitor
/// another shows, in the thread, the API and a gather.
#[test]
fn a_site_limits_its_comment_fields_for_itself() {
    run_test(async {
        let (hosts, comments) = templates().await;
        let (shut, open) = (seed_site("p10shut").await, seed_site("p10open").await);
        limit(&shut, &comments, "mood").await;
        let query = format!("bg11p10_{}", suffix());
        register(&query, &comments, json!({})).await;
        for (site, shown) in [(&shut, false), (&open, true), (&shut, false)] {
            let word = format!("glad{}", suffix());
            site.comment(&hosts, json!({ "mood": word }))
                .await
                .expect("a comment");
            let host: Uuid = sqlx::query_scalar(
                "SELECT host_id FROM item WHERE tenant_id = $1 AND fields ->> 'mood' = $2",
            )
            .bind(site.tenant)
            .bind(&word)
            .fetch_one(&app().db)
            .await
            .unwrap();
            let visitor = Browser::visitor_of(site);
            for path in [
                format!("/item/{host}"),
                format!("/api/v1/item/{host}/comments"),
                format!("/api/v1/query/{query}/execute"),
            ] {
                let html = visitor.page(&path).await;
                assert!(
                    html.contains("said here") || path.contains("query"),
                    "{path}: {html}"
                );
                assert_eq!(
                    html.contains(&word),
                    shown,
                    "{} {path}: {html}",
                    site.machine
                );
            }
        }
    });
}

/// Register the gather `id` of comments of the type `comments`, with `more`.
async fn register(id: &str, comments: &str, more: Value) {
    let mut definition = json!({
        "base_table": "item", "kinds": ["comment"], "item_type": comments,
        "sorts": [{ "field": "created", "direction": "desc" }]
    });
    for (key, value) in more.as_object().unwrap() {
        definition[key] = value.clone();
    }
    let query = serde_json::from_value(json!({
        "query_id": id, "label": "BG11p10", "definition": definition,
        "display": { "items_per_page": 50 }, "plugin": "core"
    }))
    .expect("a gather");
    app()
        .state
        .gather()
        .register_query(query)
        .await
        .expect("register the gather");
}

/// A gather over every site shows a comment's added fields to an administrator
/// alone: the rows are of many sites, each with limits, fields and types of its
/// own, which the main site's say nothing of.
#[test]
fn a_network_wide_gather_shows_no_added_field() {
    run_test(async {
        let (hosts, comments) = templates().await;
        forget_items_of(&[&comments, &hosts]);
        let site = seed_site("p10wide").await;
        limit(&site, &comments, "mood").await;
        let types = app().state.content_types();
        site.on(types.add_field(&comments, "place", "Place", "text"))
            .await
            .expect("a field of the site's own");
        app().state.content_types().reload_from_db().await.unwrap();
        let mut words = Vec::new();
        for _ in 0..2 {
            let (mood, place) = (format!("glad{}", suffix()), format!("oslo{}", suffix()));
            site.comment(&hosts, json!({ "mood": mood, "place": place }))
                .await
                .expect("a comment");
            words.push((mood, place));
        }
        // Two of the main site's own: the others' are on items a visitor of this
        // host may not see, so only these show what a listing would print.
        let speaker = type_name("speaker");
        app()
            .create_test_admin(&speaker, PASSWORD, &format!("{speaker}@{BASE_DOMAIN}"))
            .await;
        let mut main = Site::main();
        main.owner = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&speaker)
            .fetch_one(&app().db)
            .await
            .unwrap();
        for _ in 0..2 {
            let ours = format!("glad{}", suffix());
            main.comment(&hosts, json!({ "mood": ours }))
                .await
                .expect("a comment");
            words.push((ours, format!("oslo{}", suffix())));
        }
        let asked = json!({ "field": "search_vector", "operator": "full_text_search",
                            "value": words[2].0 });
        let gathers: Vec<(String, Value)> = vec![
            ("listed".to_string(), json!({})),
            ("of any type".to_string(), json!({ "item_type": null })),
            ("searched".to_string(), json!({ "filters": [asked] })),
        ]
        .into_iter()
        .chain(["mood", "place"].into_iter().flat_map(|field| {
            let path = format!("fields.{field}");
            let word = if field == "mood" {
                &words[0].0
            } else {
                &words[0].1
            };
            let chosen = json!({ "field": path, "operator": "equals", "value": word });
            let options = json!({ "field": path, "operator": "equals", "value": null,
                                  "exposed": true });
            let joined = json!({ "item_type": hosts, "kinds": ["content"],
                "relationships": [{ "name": "said", "target_table": "item", "join_type": "inner",
                    "local_field": "id", "foreign_field": "host_id", "conditions": [chosen] }],
                "fields": [{ "field_name": "id" },
                           { "field_name": path, "table_alias": "said", "label": "told" }] });
            let there = json!({ "item_type": hosts, "kinds": ["content"],
                "relationships": [{ "name": "said", "target_table": "item", "mode": "exists",
                    "local_field": "id", "foreign_field": "host_id", "conditions": [chosen] }] });
            [
                (format!("{field} filtered"), json!({ "filters": [chosen] })),
                (
                    format!("{field} shown"),
                    json!({ "fields": [{ "field_name": path, "label": "told" }] }),
                ),
                (
                    format!("{field} ordered"),
                    json!({ "sorts": [{ "field": path, "direction": "asc" }] }),
                ),
                (format!("{field} offered"), json!({ "filters": [options] })),
                (format!("{field} joined"), joined),
                (format!("{field} exists"), there),
            ]
        }))
        .collect();
        let visitor = Browser::visitor_of(&Site::main());
        let boss = Browser::administrator().await;
        for (what, more) in &gathers {
            let id = format!("bg11p10_{}", suffix());
            let mut more = more.clone();
            more["network_wide"] = json!(true);
            if more["item_type"].is_null() && more.get("item_type").is_some() {
                more["filters"] =
                    json!([{ "field": "type", "operator": "equals", "value": comments }]);
            }
            register(&id, &comments, more).await;
            let mut told = Vec::new();
            for browser in [&visitor, &boss] {
                let mut all = String::new();
                for path in [
                    format!("/api/v1/query/{id}/execute"),
                    format!("/gather/{id}"),
                ] {
                    all.push_str(&browser.page(&path).await);
                }
                let holds = |word: &String| all.contains(word);
                let found = words.iter().filter(|(m, p)| holds(m) || holds(p)).count();
                let answer = browser.page(&format!("/api/v1/query/{id}/execute")).await;
                let answer: Value = serde_json::from_str(&answer).unwrap();
                told.push((found, answer["total"].as_i64().unwrap()));
            }
            assert_eq!(told[0].0, 0, "{what}: a visitor is told a value");
            assert!(
                told[1].1 > 0,
                "{what}: an administrator is given the rows: {told:?}"
            );
            if ["searched", "filtered", "joined", "exists"]
                .iter()
                .any(|w| what.ends_with(w))
            {
                assert_eq!(told[0].1, 0, "{what}: the count tells a visitor");
            } else {
                assert!(told[0].1 > 0, "{what}: a visitor is given the comments");
            }
        }
        // By order: the rows come the same whatever they hold.
        for field in ["mood", "place"] {
            let id = format!("bg11p10_{}", suffix());
            let sorts = json!([{ "field": format!("fields.{field}"), "direction": "asc" }]);
            register(
                &id,
                &comments,
                json!({ "network_wide": true, "sorts": sorts }),
            )
            .await;
            let order = async || -> Vec<String> {
                let answer = visitor.page(&format!("/api/v1/query/{id}/execute")).await;
                let answer: Value = serde_json::from_str(&answer).unwrap();
                let rows = answer["data"].as_array().unwrap().clone();
                rows.iter()
                    .map(|r| r["id"].as_str().unwrap().to_string())
                    .collect()
            };
            let before = order().await;
            assert!(before.len() > 1, "{field}: rows to put in order");
            sqlx::query(
                "UPDATE item SET fields = jsonb_set(fields, ARRAY[$2], \
                     CASE WHEN id = (SELECT min(id::text)::uuid FROM item \
                                       WHERE type = $1 AND tenant_id = $3) \
                          THEN '\"zz\"'::jsonb ELSE '\"aa\"'::jsonb END) WHERE type = $1",
            )
            .bind(&comments)
            .bind(field)
            .bind(DEFAULT_TENANT_ID)
            .execute(&app().db)
            .await
            .unwrap();
            assert_eq!(before, order().await, "{field}: the order tells it");
            sqlx::query(
                "UPDATE item SET fields = jsonb_set(fields, ARRAY[$2], \
                     CASE WHEN id = (SELECT min(id::text)::uuid FROM item \
                                       WHERE type = $1 AND tenant_id = $3) \
                          THEN '\"aa\"'::jsonb ELSE '\"zz\"'::jsonb END) WHERE type = $1",
            )
            .bind(&comments)
            .bind(field)
            .bind(DEFAULT_TENANT_ID)
            .execute(&app().db)
            .await
            .unwrap();
            assert_eq!(before, order().await, "{field}: the order tells it");
        }
    });
}

/// Remove the main site's items of `types` when the test ends, however it ends:
/// comments first.
fn forget_items_of(types: &[&str]) {
    let types: Vec<String> = types.iter().map(|t| (*t).to_string()).collect();
    common::defer_cleanup(move || async move {
        for name in types {
            let _ = sqlx::query("DELETE FROM item WHERE tenant_id = $1 AND type = $2")
                .bind(DEFAULT_TENANT_ID)
                .bind(name)
                .execute(&app().db)
                .await;
        }
    });
}

/// A limit on the text of a comment, which an install may have from a release
/// that offered it, holds in a gather over every site as in any other: the text
/// is not listed, and neither a filter nor the order tells what it is.
#[test]
fn a_network_wide_gather_keeps_an_old_limit_on_the_text() {
    run_test(async {
        let (hosts, comments) = templates().await;
        forget_items_of(&[&comments, &hosts]);
        let mut main = Site::main();
        let speaker = type_name("speaker");
        app()
            .create_test_admin(&speaker, PASSWORD, &format!("{speaker}@{BASE_DOMAIN}"))
            .await;
        main.owner = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&speaker)
            .fetch_one(&app().db)
            .await
            .unwrap();
        for _ in 0..2 {
            main.comment(&hosts, json!({})).await.expect("a comment");
        }
        let hold = async |least: &str, other: &str| {
            sqlx::query(
                "UPDATE item SET fields = jsonb_set(fields, '{body,value}', to_jsonb(CASE WHEN id = \
                     (SELECT min(id::text)::uuid FROM item WHERE type = $1) THEN $2 ELSE $3 END)) \
                 WHERE type = $1",
            )
            .bind(&comments)
            .bind(least)
            .bind(other)
            .execute(&app().db)
            .await
            .unwrap();
        };
        let word = format!("glad{}", suffix());
        hold(&word, "zz").await;
        limit(&main, &comments, "body").await;
        let visitor = Browser::visitor_of(&main);
        let boss = Browser::administrator().await;
        let run = async |browser: &Browser, more: Value| -> (String, Value) {
            let id = format!("bg11p10_{}", suffix());
            let mut wide = json!({ "network_wide": true });
            for (key, value) in more.as_object().unwrap() {
                wide[key] = value.clone();
            }
            register(&id, &comments, wide).await;
            let answer = browser.page(&format!("/api/v1/query/{id}/execute")).await;
            let parsed = serde_json::from_str(&answer).unwrap();
            (answer, parsed)
        };
        let is = json!([{ "field": "fields.body", "operator": "contains", "value": word }]);
        let sorted = json!([{ "field": "fields.body", "direction": "asc" }]);
        let any = json!({ "item_type": null, "filters": [
            { "field": "type", "operator": "equals", "value": comments }, is[0]] });
        let mut told = Vec::new();
        for (what, more, rows) in [
            ("listed", json!({}), 2),
            ("filtered", json!({ "filters": is }), 0),
            ("filtered, of any type", any, 0),
            ("ordered", json!({ "sorts": sorted }), 2),
        ] {
            let (text, answer) = run(&visitor, more.clone()).await;
            if text.contains(&word) || answer["total"] != json!(rows) {
                told.push(format!("{what}: {}", answer["total"]));
            }
            let (text, _) = run(&boss, more).await;
            assert!(text.contains(&word), "{what}: an administrator reads it");
        }
        let order = async || run(&visitor, json!({ "sorts": sorted })).await.1["data"].clone();
        let ids = |rows: &Value| -> Vec<Value> {
            rows.as_array()
                .unwrap()
                .iter()
                .map(|r| r["id"].clone())
                .collect()
        };
        let before = ids(&order().await);
        hold("zz", &word).await;
        if ids(&order().await) != before {
            told.push("the order".to_string());
        }
        assert!(told.is_empty(), "a visitor is told: {told:#?}");
    });
}

/// A network may have a content type of its own named `comment`: its comments
/// then have the kernel's fields and no type to copy. A site adopts any content
/// type there, is made without a copy of that one, and the type can be deleted.
#[test]
fn a_network_whose_comment_is_a_content_type_goes_on_as_before() {
    run_test(async {
        let db = common::migrated_db::migrated_scratch_db("bg11p10_named").await;
        let pool = db.pool();
        let make = async |machine: &str| {
            tenant_service::create_site_with_new_owner(
                pool,
                machine,
                machine,
                "owner",
                &format!("owner-{machine}@{BASE_DOMAIN}"),
                Some(BASE_DOMAIN),
                Some(NETWORK_HOST),
                None,
            )
            .await
            .expect("create site")
        };
        let before = make("before").await;
        sqlx::query("DELETE FROM site_item_type WHERE type = 'comment'")
            .execute(pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM item_type WHERE type = 'comment'")
            .execute(pool)
            .await
            .unwrap();
        for (name, settings) in [
            ("comment", json!({ "fields": [] })),
            ("plain", json!({ "fields": [] })),
            ("naming", json!({ "fields": [], "comment_type": "comment" })),
        ] {
            sqlx::query(
                "INSERT INTO item_type (type, label, plugin, settings, template) \
                 VALUES ($1, $1, 'core', $2, true)",
            )
            .bind(name)
            .bind(settings)
            .execute(pool)
            .await
            .unwrap();
        }
        let mut told = Vec::new();
        for name in ["plain", "naming"] {
            let adopted = site_templates::adopt(pool, "before", "item_type", name, false).await;
            told.push((name, adopted.map(|_| ()).map_err(|e| format!("{e:#}"))));
        }
        assert_eq!(told, [("plain", Ok(())), ("naming", Ok(()))]);
        let has = async |tenant: Uuid| -> i64 {
            sqlx::query_scalar(
                "SELECT count(*) FROM site_item_type WHERE type = 'comment' AND tenant_id = $1",
            )
            .bind(tenant)
            .fetch_one(pool)
            .await
            .unwrap()
        };
        assert_eq!(has(before.tenant.id).await, 0, "adoption copied it");
        // A site made now takes it as it takes any content type of the network;
        // what a plugin's types bring to the sites that are there does not.
        site_templates::give_item_types(pool, &["naming".to_string(), "plain".to_string()])
            .await
            .expect("give the sites the types");
        assert_eq!(has(before.tenant.id).await, 0, "every site was given it");
        make("after").await;
        let deleted = ItemType::delete(pool, "comment").await;
        assert!(deleted.expect("it is no comment type, so nothing names it"));
        db.drop_at_exit();
    });
}

/// What a test that writes archives holds: a worker takes whichever job waits, and
/// would take another test's.
const ARCHIVES: &str = "comment_types_per_site_test archives";

/// The export document of an archive `writer` asked for on site `tenant`, or of
/// every site.
async fn archive_of(writer: Uuid, tenant: Option<Uuid>) -> Value {
    archive_by(writer, tenant, |_| {}).await
}

/// [`archive_of`], by a worker `change` had its way with.
async fn archive_by(
    writer: Uuid,
    tenant: Option<Uuid>,
    change: impl FnOnce(&mut ArchiveWorker),
) -> Value {
    let app = app();
    let storage = app.state.files().storage().clone();
    let mut worker = ArchiveWorker {
        pool: app.db.clone(),
        storage: storage.clone(),
        sessions: app.state.session_registry().clone(),
        mail: None,
        site_url: format!("https://{NETWORK_HOST}"),
        domains: app.state.tenant_domains().clone(),
        part_max: 64 * 1024 * 1024,
        retention_hours: 1,
        dispatcher: app.state.tap_dispatcher().clone(),
        tap_services: app.state.tap_services().clone(),
        permissions: app.state.permissions().clone(),
    };
    change(&mut worker);
    let job = Uuid::now_v7();
    sqlx::query("INSERT INTO data_export_job (id, user_id, tenant_id) VALUES ($1, $2, $3)")
        .bind(job)
        .bind(writer)
        .bind(tenant)
        .execute(&app.db)
        .await
        .unwrap();
    worker.run().await.expect("write the archive");
    let (status, parts): (String, Value) =
        sqlx::query_as("SELECT status, parts FROM data_export_job WHERE id = $1")
            .bind(job)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(status, "ready");
    let uri = parts[0]["uri"].as_str().unwrap();
    let mut stream = storage.read_stream(uri, None).await.unwrap().stream;
    let mut bytes = Vec::new();
    while let Some(chunk) = tokio_stream::StreamExt::next(&mut stream).await {
        bytes.extend_from_slice(&chunk.unwrap());
    }
    storage.delete(uri).await.unwrap();
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    serde_json::from_reader(archive.by_name("export.json").unwrap()).unwrap()
}

/// An archive is decided as the person, on the site their comment is on, whether
/// the job names that site or none: what a role there shows them is in it, and
/// what the site limits is not, though the job runs as nobody.
#[test]
fn an_archive_asks_each_site_what_its_writer_may_see() {
    use trovato_kernel::content::field_limits::permission;
    run_test(async {
        let app = app();
        common::hold_across_processes(&app.db, ARCHIVES).await;
        let (hosts, comments) = templates().await;
        let types = app.state.content_types();
        types
            .add_field(&comments, "see", "See also", "link")
            .await
            .expect("a link");
        let (granted, shut) = (seed_site("p10grant").await, seed_site("p10shut").await);
        let mut elsewhere = None;
        for site in [&granted, &shut] {
            let limit = FieldLimits {
                view: true,
                edit: true,
            };
            site.on(types.set_field_limits(&comments, &[("mood".to_string(), limit)]))
                .await
                .expect("limit the mood");
        }
        sqlx::query(
            "INSERT INTO role_permissions (role_id, permission) SELECT id, $2 FROM roles \
             WHERE tenant_id = $1 AND machine_name = 'authenticated'",
        )
        .bind(granted.tenant)
        .bind(permission("view", &comments, "mood"))
        .execute(&app.db)
        .await
        .unwrap();
        app.state.permissions().invalidate_all();
        for (site, sees) in [(&Site::main(), true), (&granted, true), (&shut, false)] {
            let name = type_name("writer");
            app.create_test_user(&name, PASSWORD, &format!("{name}@{BASE_DOMAIN}"))
                .await;
            let writer: Uuid =
                sqlx::query_scalar("UPDATE users SET tenant_id = $2 WHERE name = $1 RETURNING id")
                    .bind(&name)
                    .bind(site.tenant)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            site.comment(&hosts, json!({ "mood": "glad" }))
                .await
                .unwrap();
            // A link to the item talked about, which the writer may open, and one to
            // an item of another site, which is on no page of this one.
            let here: Uuid =
                sqlx::query_scalar("SELECT id FROM item WHERE type = $1 AND tenant_id = $2")
                    .bind(&hosts)
                    .bind(site.tenant)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            let link = |id: Uuid| json!({ "target_item": id, "title": "See" });
            let mut see = vec![link(here)];
            see.extend(elsewhere.replace(here).map(link));
            sqlx::query(
                "UPDATE item SET author_id = $1, fields = fields || $4 \
                 WHERE kind = 1 AND type = $2 AND tenant_id = $3",
            )
            .bind(writer)
            .bind(&comments)
            .bind(site.tenant)
            .bind(json!({ "gone": "of old", "see": see }))
            .execute(&app.db)
            .await
            .unwrap();
            for tenant in [None, Some(site.tenant)] {
                let export = archive_of(writer, tenant).await;
                let mine = export["comments"].as_array().unwrap();
                assert_eq!(mine.len(), 1, "{export}");
                let mut may = json!({ "see": [link(here)] });
                if sees {
                    may["mood"] = json!("glad");
                }
                let what = format!("{}, job of {tenant:?}", site.machine);
                assert_eq!(mine[0]["trovato:fields"], may, "{what}");
            }
        }
    });
}

/// A store in which copying an upload into an archive takes so long that,
/// meanwhile, the mood of the comments of a type is limited and an item is
/// unpublished.
struct Meanwhile {
    store: std::sync::Arc<dyn FileStorage>,
    comments: String,
    unpublished: Uuid,
}

#[async_trait::async_trait]
impl FileStorage for Meanwhile {
    async fn write(&self, uri: &str, data: &[u8]) -> anyhow::Result<()> {
        self.store.write(uri, data).await
    }
    async fn read(&self, uri: &str) -> anyhow::Result<Vec<u8>> {
        let app = app();
        let limit = FieldLimits {
            view: true,
            edit: true,
        };
        Site::main()
            .on(app
                .state
                .content_types()
                .set_field_limits(&self.comments, &[("mood".to_string(), limit)]))
            .await
            .expect("limit the mood");
        sqlx::query("UPDATE item SET status = 0 WHERE id = $1")
            .bind(self.unpublished)
            .execute(&app.db)
            .await?;
        app.state.items().invalidate(self.unpublished);
        self.store.read(uri).await
    }
    async fn delete(&self, uri: &str) -> anyhow::Result<()> {
        self.store.delete(uri).await
    }
    async fn exists(&self, uri: &str) -> anyhow::Result<bool> {
        self.store.exists(uri).await
    }
    fn public_url(&self, uri: &str) -> String {
        self.store.public_url(uri)
    }
    fn scheme(&self) -> &'static str {
        self.store.scheme()
    }
    async fn check_usable(&self) -> anyhow::Result<()> {
        self.store.check_usable().await
    }
    fn describe(&self) -> String {
        "meanwhile".to_string()
    }
}

/// A comment of a new account on the main site, that says how it feels and links
/// to the item it is about: its type, its writer and that item.
async fn a_felt_comment() -> (String, Uuid, Uuid) {
    let app = app();
    let (hosts, comments) = templates().await;
    let name = type_name("writer");
    let writer_name = name.clone();
    common::defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM file_managed WHERE owner_id = (SELECT id FROM users WHERE name = $1)",
            "DELETE FROM users WHERE name = $1",
        ] {
            let _ = sqlx::query(sql).bind(&writer_name).execute(&app.db).await;
        }
    });
    forget_all(None, &[&comments, &hosts]);
    app.state
        .content_types()
        .add_field(&comments, "see", "See also", "link")
        .await
        .expect("a link");
    app.create_test_user(&name, PASSWORD, &format!("{name}@{BASE_DOMAIN}"))
        .await;
    let writer: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(&name)
        .fetch_one(&app.db)
        .await
        .unwrap();
    Site::main()
        .comment(&hosts, json!({ "mood": "glad" }))
        .await
        .unwrap();
    let about: Uuid = sqlx::query_scalar("SELECT id FROM item WHERE type = $1")
        .bind(&hosts)
        .fetch_one(&app.db)
        .await
        .unwrap();
    sqlx::query("UPDATE item SET author_id = $1, fields = fields || $3 WHERE type = $2")
        .bind(writer)
        .bind(&comments)
        .bind(json!({ "see": { "target_item": about, "title": "Merger" } }))
        .execute(&app.db)
        .await
        .unwrap();
    (comments, writer, about)
}

/// What is taken from a person while their uploads are copied is not in the
/// document written after them: a field limited, an item unpublished.
#[test]
fn an_archive_is_decided_when_its_document_is_written() {
    run_test(async {
        let app = app();
        common::hold_across_processes(&app.db, ARCHIVES).await;
        let (comments, writer, about) = a_felt_comment().await;
        let before = archive_of(writer, None).await;
        assert_eq!(
            before["comments"][0]["trovato:fields"],
            json!({ "mood": "glad", "see": { "target_item": about, "title": "Merger" } })
        );
        sqlx::query(
            "INSERT INTO file_managed (id, owner_id, filename, uri, filemime, filesize, status, \
             created, changed) VALUES ($1, $2, 'long.txt', $3, 'text/plain', 1, 1, 0, 0)",
        )
        .bind(Uuid::now_v7())
        .bind(writer)
        .bind(format!("local://long/{}.txt", suffix()))
        .execute(&app.db)
        .await
        .unwrap();
        let after = archive_by(writer, None, |worker| {
            worker.storage = std::sync::Arc::new(Meanwhile {
                store: worker.storage.clone(),
                comments,
                unpublished: about,
            });
        })
        .await;
        assert_eq!(after["comments"].as_array().unwrap().len(), 1, "{after}");
        assert_eq!(after["comments"][0].get("trovato:fields"), None, "{after}");
        // Nothing failed: what they may not see is not told of.
        assert_eq!(after["not_included"], before["not_included"]);
    });
}

/// When what a person may see of their comments' fields cannot be decided, the
/// document leaves the fields out and says so, without naming one.
#[test]
fn an_archive_says_that_fields_were_left_out_undecided() {
    run_test(async {
        let (_, writer, _) = a_felt_comment().await;
        let said = json!("Some fields of your comments.");
        let whole = archive_of(writer, None).await;
        assert!(
            !whole["not_included"].as_array().unwrap().contains(&said),
            "{whole}"
        );
        let export = archive_by(writer, None, |worker| {
            // Services that decide nothing: they know no item service.
            let http = worker.tap_services.http.clone();
            worker.tap_services =
                RequestServices::for_background(worker.pool.clone(), None, None, http);
        })
        .await;
        assert_eq!(export["comments"][0].get("trovato:fields"), None);
        assert!(
            export["not_included"].as_array().unwrap().contains(&said),
            "{export}"
        );
        assert!(!export.to_string().contains("mood"), "{export}");
    });
}

/// A template adopted in place of a site's comment type waits for no comment that is held
/// to be written: that write waits for the adoption, which locks no comment.
#[test]
fn an_adopted_comment_type_waits_for_no_comment_that_waits_for_it() {
    run_test(async {
        let site = seed_site("p10adopt").await;
        forget_all(Some(site.tenant), &[]);
        let (hosts, comments) = templates().await;
        forget_all(None, &[&comments, &hosts]);
        site_templates::adopt(&app().db, &site.machine, "item_type", &hosts, false)
            .await
            .expect("adopt the content type");
        let types = app().state.content_types();
        types.reload_from_db().await.unwrap();
        site.on(types.add_field(&comments, "place", "Place", "text"))
            .await
            .unwrap();
        site.comment(&hosts, json!({ "mood": "calm" }))
            .await
            .expect("a comment");

        let mut edit = app().db.begin().await.unwrap();
        let held: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM item WHERE tenant_id = $1 AND type = $2 FOR UPDATE")
                .bind(site.tenant)
                .bind(&comments)
                .fetch_all(&mut *edit)
                .await
                .unwrap();
        assert_eq!(held.len(), 1);
        let edits: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
            .fetch_one(&mut *edit)
            .await
            .unwrap();
        let (machine, name) = (site.machine.clone(), comments.clone());
        let adopts = tokio::spawn(async move {
            site_templates::adopt(&app().db, &machine, "item_type", &name, true).await
        });
        let waits = "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                                    WHERE $1 = ANY (pg_blocking_pids(pid)))";
        while !adopts.is_finished() {
            let waits = sqlx::query_scalar::<_, bool>(waits).bind(edits);
            if waits.fetch_one(&app().db).await.unwrap() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let edited = sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
            .bind(held[0])
            .bind(json!({ "mood": "glad" }))
            .execute(&mut *edit)
            .await;
        edited.expect("the comment is written");
        edit.commit().await.unwrap();
        adopts.await.unwrap().expect("the template is adopted");
        assert_eq!(
            site.fields_of(&comments).await.unwrap(),
            ["body", "parent", "tombstone", "mood"]
        );
    });
}
