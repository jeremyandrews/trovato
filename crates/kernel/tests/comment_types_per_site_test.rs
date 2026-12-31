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
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItem, ItemType, User};
use trovato_kernel::services::{site_templates, tenant_service};
use trovato_kernel::tap::UserContext;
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
        let ip = common::test_ip_for(&Uuid::now_v7().to_string());
        let login = Request::post("/user/login/json")
            .header(header::HOST, &site.host)
            .header("content-type", "application/json")
            .header("x-forwarded-for", &ip)
            .body(Body::from(
                json!({ "username": "owner", "password": PASSWORD }).to_string(),
            ))
            .unwrap();
        let response = app().request(login).await;
        assert_eq!(response.status(), StatusCode::OK, "sign the owner in");
        Self {
            host: site.host.clone(),
            ip,
            cookies: extract_cookies(&response),
        }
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
