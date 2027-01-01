#![allow(clippy::unwrap_used, clippy::expect_used)]
//! What outlives one request or one site: a page kept for the next visitor, and a
//! gather of every site (BG11 part 14). A field its site closes is gone from both at
//! once, and a row is judged by its own site's profile type.
//!
//! One app on a database of its own, as these change the network's profile type and
//! keep pages.
//!
//! Requires Postgres and Redis.

mod common;
#[path = "common/profiles.rs"]
mod profiles;

use axum::body::Body;
use axum::http::{Request, header};
use common::{TestApp, run_test};
use profiles::{admin, change, on, one_profile, owner};
use serde_json::{Value, json};
use sqlx::PgPool;
use trovato_kernel::gather::QueryContext;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::UpdateUser;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.profile-fields.invalid";
const BASE_DOMAIN: &str = "profile-fields.invalid";
const KEPT: &str = "x-trovato-page-cache";

async fn own_app(prefix: &str) -> (trovato_test_utils::ScratchDb, &'static TestApp) {
    let own = common::migrated_db::migrated_scratch_db(prefix).await;
    let app = TestApp::with_config(|config| {
        config.database_url = own.url();
        config.runtime.page_cache.ttl_secs = 600;
        config.runtime.edge_cache.max_age = 60;
        config.runtime.edge_cache.s_maxage = 600;
        config.runtime.tenant_resolution = TenantResolution::Host;
        config.runtime.network_host = Some(NETWORK_HOST.to_string());
        config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
    })
    .await;
    let app: &'static TestApp = Box::leak(Box::new(app));
    let held = ["access content", "access user profiles"];
    sqlx::query(
        "INSERT INTO role_permissions (role_id, permission) \
         SELECT r.id, p FROM roles r, unnest($1::text[]) p \
         WHERE r.machine_name IN ('anonymous', 'authenticated') ON CONFLICT DO NOTHING",
    )
    .bind(&held[..])
    .execute(&app.db)
    .await
    .unwrap();
    app.state.permissions().invalidate_all();
    (own, app)
}

async fn field(app: &TestApp, site: Uuid, name: &str, visibility: &str) {
    let types = app.state.content_types();
    on(site, types.add_field("profile", name, name, "text"))
        .await
        .unwrap();
    show(app, site, name, visibility).await;
}

async fn show(app: &TestApp, site: Uuid, name: &str, visibility: &str) {
    let types = app.state.content_types();
    on(
        site,
        types.set_field_setting("profile", name, "visibility", json!(visibility)),
    )
    .await
    .unwrap();
}

async fn tell(app: &TestApp, site: Uuid, [id, profile]: [Uuid; 2], fields: Value) {
    let items = app.state.items();
    on(site, items.update(profile, change(fields), &owner(id)))
        .await
        .unwrap()
        .unwrap();
}

/// An account of the network with its profile.
async fn person(app: &TestApp, name: &str) -> [Uuid; 2] {
    let made = app
        .state
        .users()
        .create(profiles::input(name), &admin(), "admin")
        .await
        .unwrap();
    [made.id, one_profile(&app.db, made.id, name).await]
}

/// A visitor's page, whether it was a kept one, and its tags.
async fn visit(app: &TestApp, path: &str) -> (String, bool) {
    trovato_kernel::edge_cache::drain_now(&app.state).await;
    let request = Request::get(path)
        .header(header::HOST, NETWORK_HOST)
        .body(Body::empty())
        .unwrap();
    let response = app.request(request).await;
    let kept = response.headers().get(KEPT).is_some_and(|v| v == "hit");
    let body = axum::body::to_bytes(response.into_body(), 16 << 20)
        .await
        .unwrap();
    (String::from_utf8_lossy(&body).into_owned(), kept)
}

async fn italian(db: &PgPool) {
    sqlx::query(
        "INSERT INTO language (id, label, weight, is_default) VALUES ('it', 'Italian', 1, false) \
         ON CONFLICT DO NOTHING",
    )
    .execute(db)
    .await
    .unwrap();
}

/// A page and a listing kept for visitors show no more than one made now, whatever
/// was changed since.
#[test]
fn a_kept_page_never_shows_a_field_that_was_closed() {
    run_test(async {
        let (_db, app) = own_app("bg11_p14b_kept").await;
        italian(&app.db).await;
        let site = DEFAULT_TENANT_ID;
        field(app, site, "field_town", "public").await;
        let ada = person(app, "ada").await;
        let [id, profile] = ada;
        tell(app, site, ada, json!({ "field_town": "Zuidlaren" })).await;
        let listing = format!("bg11p14_{}", Uuid::now_v7().simple());
        let query = serde_json::from_value(json!({
            "query_id": listing, "label": "People", "description": null,
            "plugin": "core", "created": 0, "changed": 0,
            "definition": { "base_table": "item", "kinds": ["profile"],
                "filters": [{ "field": "fields.field_town", "operator": "is_not_null",
                    "value": null }] },
            "display": { "items_per_page": 50 },
        }))
        .unwrap();
        app.state.gather().register_query(query).await.unwrap();

        let page = format!("/it/user/{id}");
        let listed = format!("/it/gather/{listing}");
        let pages = [page.as_str(), listed.as_str()];
        // Seen twice: made, and kept.
        async fn seen(app: &TestApp, pages: &[&str], what: &str, says: Option<&str>) {
            for path in pages {
                let (html, _) = visit(app, path).await;
                // What another test of the process writes empties the cache between
                // two visits now and then.
                let mut tries = 0;
                let again = loop {
                    let (again, kept) = visit(app, path).await;
                    if kept {
                        break again;
                    }
                    tries += 1;
                    assert!(tries < 25, "{what}: {path} is kept: {html}");
                };
                assert_eq!(html, again, "{what}: {path}");
                if path.contains("/user/") || says.is_none() {
                    for town in ["Zuidlaren", "Assen", "Gieten"] {
                        assert_eq!(html.contains(town), says == Some(town), "{what}: {path}");
                    }
                }
            }
        }
        seen(app, &pages, "public", Some("Zuidlaren")).await;
        tell(app, site, ada, json!({ "field_town": "Assen" })).await;
        seen(app, &pages, "a new value", Some("Assen")).await;
        show(app, site, "field_town", "members").await;
        seen(app, &pages, "for members", None).await;
        show(app, site, "field_town", "public").await;
        seen(app, &pages, "public again", Some("Assen")).await;
        show(app, site, "field_town", "private").await;
        seen(app, &pages, "private", None).await;
        show(app, site, "field_town", "public").await;
        tell(app, site, ada, json!({})).await;
        seen(app, &pages, "nothing said", None).await;
        // A page with no field to show is made again when there is one.
        tell(app, site, ada, json!({ "field_town": "Gieten" })).await;
        seen(app, &pages, "said later", Some("Gieten")).await;
        let words = json!({ "field_town": "Assen" });
        let by = UserContext::administrator(id, Vec::new());
        app.state
            .items()
            .save_translation(profile, "it", "P", &words, &by)
            .await
            .unwrap();
        seen(app, &pages[..1], "in Italian", Some("Assen")).await;
        // A page a signed in person sees is never the next visitor's.
        let block = UpdateUser {
            status: Some(0),
            ..Default::default()
        };
        app.state.users().update(id, block, &by).await.unwrap();
        for path in pages {
            let (html, _) = visit(app, path).await;
            assert!(
                !html.contains("Assen") && !html.contains("Gieten"),
                "{path}"
            );
        }
        let open = UpdateUser {
            status: Some(1),
            ..Default::default()
        };
        app.state.users().update(id, open, &by).await.unwrap();
        seen(app, &pages[..1], "open again", Some("Assen")).await;
        let other = person(app, "bert").await[0];
        app.state
            .users()
            .delete(
                id,
                &UserContext::administrator(other, Vec::new()),
                app.state.session_registry(),
            )
            .await
            .unwrap();
        for path in pages {
            let (html, _) = visit(app, path).await;
            assert!(
                !html.contains("Assen") && !html.contains("Gieten"),
                "{path}"
            );
        }
    });
}

/// The type of the network says nothing of a site's profiles, nor theirs of it.
#[test]
fn a_gather_of_every_site_shows_no_field_its_own_site_keeps() {
    run_test(async {
        let (_db, app) = own_app("bg11_p14b_wide").await;
        let made = trovato_kernel::services::tenant_service::create_site_with_new_owner(
            &app.db,
            "Second",
            "second",
            "owner",
            "owner@example.com",
            Some(BASE_DOMAIN),
            Some(NETWORK_HOST),
            None,
        )
        .await
        .unwrap();
        let site = made.tenant.id;
        field(app, DEFAULT_TENANT_ID, "field_town", "public").await;
        field(app, site, "field_town", "private").await;
        let ada = person(app, "ada").await;
        tell(
            app,
            DEFAULT_TENANT_ID,
            ada,
            json!({ "field_town": "Assen" }),
        )
        .await;
        let theirs = one_profile(&app.db, made.owner_id, "the owner").await;
        let them = [made.owner_id, theirs];

        tell(app, site, them, json!({ "field_town": "Gieten" })).await;
        for (id, words) in [(ada[1], "Assen IT"), (theirs, "Gieten IT")] {
            common::translate(&app.db, id, "it", "P", json!({ "field_town": words })).await;
        }
        let holds = |more: &[&str]| -> Vec<String> {
            let all = ["access content", "access user profiles"];
            all.iter().chain(more).map(|p| (*p).to_string()).collect()
        };
        let viewer = UserContext::authenticated(Uuid::now_v7(), holds(&[]));
        // Who administers the accounts of the network's own site, and who the network.
        let manager = UserContext::authenticated(Uuid::now_v7(), holds(&["administer users"]));
        let network_admin = UserContext::administrator(Uuid::now_v7(), holds(&[]));
        let network = Scope {
            tenant: DEFAULT_TENANT_ID,
            network_host: true,
        };
        let run = async |viewer: &UserContext, more: Value| {
            let mut definition = json!({ "base_table": "item", "network_wide": true,
                "kinds": ["profile", "translation"] });
            for (key, value) in more.as_object().unwrap() {
                definition[key] = value.clone();
            }
            let context = QueryContext {
                current_user_id: Some(viewer.id),
                viewer: Some(viewer.clone()),
                ..Default::default()
            };
            let result = tenant_scope::scope(
                network,
                Box::pin(app.state.gather().execute_definition(
                    &serde_json::from_value(definition).unwrap(),
                    &serde_json::from_value(json!({ "items_per_page": 50 })).unwrap(),
                    1,
                    Default::default(),
                    LIVE_STAGE_ID,
                    &context,
                )),
            )
            .await
            .unwrap();
            (json!(result.items).to_string(), result.total)
        };
        let mut told = Vec::new();
        // A member is listed nobody of another site, whose accounts are not known here;
        // and only who administers the network the translation of a profile there.
        for (who, viewer, listed, theirs_too) in [
            ("a member", &viewer, 2, false),
            ("who administers accounts", &manager, 3, false),
            ("who administers the network", &network_admin, 4, true),
        ] {
            let (rows, total) = run(viewer, json!({})).await;
            assert!(rows.contains("Assen"), "{who}: {rows}");

            assert_eq!(total, listed, "{who}: {rows}");
            if rows.contains("Gieten") != theirs_too {
                told.push(format!("{who}: {rows}"));
            }
            let columns = json!({ "fields": [{ "field_name": "id" },
                { "field_name": "fields.field_town", "label": "town" }] });
            let (rows, total) = run(viewer, columns).await;
            assert_eq!(total, listed, "{who}");
            if rows.contains("Gieten") != theirs_too {
                told.push(format!("{who}, a column: {rows}"));
            }
            for (value, found) in [
                ("Assen", 1),
                ("Gieten", u64::from(theirs_too)),
                ("Assen IT", 1),
                ("Gieten IT", u64::from(theirs_too)),
            ] {
                let filter = json!({ "filters": [{ "field": "fields.field_town",
                    "operator": "equals", "value": value }] });
                let total = run(viewer, filter).await.1;
                if total != found {
                    told.push(format!("{who}: {total} found by {value}"));
                }
            }
            let sort = json!({ "sorts": [{ "field": "fields.field_town", "direction": "asc" }] });
            if run(viewer, sort).await.0.contains(&theirs.to_string()) != theirs_too {
                told.push(format!("{who}: the order"));
            }
        }
        assert!(told.is_empty(), "{told:#?}");
        let wide = json!({ "base_table": "item", "network_wide": true, "kinds": ["profile"] });
        let options = tenant_scope::scope(
            network,
            Box::pin(async {
                let gather = app.state.gather();
                let access = gather
                    .facet_access(
                        &serde_json::from_value(wide).unwrap(),
                        &viewer,
                        &[LIVE_STAGE_ID],
                    )
                    .await
                    .unwrap();
                let found = gather
                    .fetch_distinct_values("fields.field_town", "profile", &access)
                    .await
                    .unwrap();
                found.values.clone()
            }),
        )
        .await;
        assert_eq!(options, ["Assen"]);
    });
}
