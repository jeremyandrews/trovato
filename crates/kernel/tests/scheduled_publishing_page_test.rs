#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The admin "Scheduled" link opens a page (B394), and no in tree plugin menu
//! entry under an admin section answers 404 unannounced.
//!
//! Two defects were reproduced here first, on `a21a5444`:
//!
//! 1. `trovato_scheduled_publishing`'s `tap_menu` declared
//!    `/admin/content/scheduled` as a page style entry with no callback. A page
//!    entry is navigation only (`routes::plugin_api` serves a plugin entry only
//!    when `handler_type` is `api`), so the address answered 404.
//! 2. The plugin's only listing, the gather `scheduled_items`, answered 500 at
//!    `/gather/scheduled_items`. Cause, from the failing run's response (the
//!    request logs the same message): `GatherService::validate_definition_with`
//!    (`gather/gather_service.rs`, the filter field check) rejects the filter
//!    field `fields->>'field_publish_on'` with `Query validation failed: Filter
//!    field 'fields->>'field_publish_on'' contains invalid characters` before
//!    any SQL runs, and the route maps that to a 500 `internal_error`. The form the builder reads is
//!    `fields.field_publish_on`, a JSONB path. (An empty `fields` list
//!    and a missing permission are defects too, but not the cause of the 500.)
//!
//! Requires Postgres + Redis and the built plugin `.wasm` files
//! (`scripts/ci-build-plugins.sh`).

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::TestApp;
use uuid::Uuid;

const PERM: &str = "schedule publishing";
const LIVE_STAGE: &str = "0193a5a0-0000-7000-8000-000000000001";

/// Admin menu entries of in tree plugins that nothing serves yet (B394 problem
/// 4, `docs/admin/inventory.md`). Fixing them is a separate piece of work. The
/// test fails on a 404 not named here, and on a path named here that no longer
/// answers 404, so the list can only shrink on purpose.
// Not listed: `/admin/config/ai` (declared with no parent, so it is not drawn
// under a section) and `/admin/categories/:id/terms` (takes a parameter).
const KNOWN_UNROUTED: &[&str] = &[
    "/admin/config/translate",
    "/admin/config/content-locking",
    "/admin/config/image-styles",
    "/admin/config/locale",
    "/admin/config/locale/import",
    "/admin/config/oauth",
    "/admin/config/seo",
    "/admin/config/webhooks",
    "/admin/categories",
];

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
/// The `plugin_status` rows as they were before the fixture installed every
/// plugin: `None` for a plugin that had no row, `Some((status, version,
/// updated_at))` for one that did. Each test restores them.
/// One plugin row as it was: status, version, update time.
type PluginRow = (i16, String, i64);
static BEFORE: std::sync::OnceLock<Vec<(String, Option<PluginRow>)>> = std::sync::OnceLock::new();

/// Register the restoring of the plugin rows the fixture installed: a row the
/// fixture added is deleted, one that existed gets its status, version and
/// update time back. Idempotent, and harmless to a test still running: the
/// kernel read them at boot.
fn own_plugin_rows() {
    let db = app().db.clone();
    common::defer_cleanup(move || async move {
        for (name, was) in BEFORE.get().cloned().unwrap_or_default() {
            match was {
                None => {
                    sqlx::query("DELETE FROM plugin_status WHERE name = $1")
                        .bind(&name)
                        .execute(&db)
                        .await
                        .ok();
                }
                Some((status, version, updated_at)) => {
                    sqlx::query(
                        "UPDATE plugin_status SET status = $2, version = $3, updated_at = $4 \
                         WHERE name = $1",
                    )
                    .bind(&name)
                    .bind(status)
                    .bind(version)
                    .bind(updated_at)
                    .execute(&db)
                    .await
                    .ok();
                }
            }
        }
    });
}

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app()))
            .join()
            .expect("scheduled publishing fixture app init thread panicked")
    })
}

/// Every in tree plugin that ships a built module, installed and enabled
/// before the kernel boots, so its menu entries and migrations load.
async fn build_app() -> TestApp {
    trovato_test_utils::env::load_dotenv();
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&database_url).await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .expect("failed to connect for fixture setup");
    let mut before = Vec::new();
    for name in in_tree_plugins() {
        let was: Option<PluginRow> =
            sqlx::query_as("SELECT status, version, updated_at FROM plugin_status WHERE name = $1")
                .bind(&name)
                .fetch_optional(&pool)
                .await
                .expect("read plugin_status");
        before.push((name.clone(), was));
        trovato_kernel::plugin::status::install_plugin(&pool, &name, "1.0.0")
            .await
            .unwrap_or_else(|e| panic!("failed to install '{name}': {e:#}"));
    }
    pool.close().await;
    let _ = BEFORE.set(before);

    TestApp::for_site(|config| {
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
    })
    .await
}

/// The plugins under `plugins/` named `trovato_*` that have a built module.
/// Fixtures named `test_*` are left out: they exist to exercise one contract
/// each and several conflict with one another.
fn in_tree_plugins() -> Vec<String> {
    let dir = common::project_root().join("plugins");
    // A plugin that declares menu entries must have its module built, or the guard
    // below would silently never see its entries.
    for entry in std::fs::read_dir(&dir).expect("read plugins/").flatten() {
        let n = entry.file_name().to_string_lossy().into_owned();
        let manifest = dir.join(&n).join(format!("{n}.info.toml"));
        if n.starts_with("trovato_")
            && std::fs::read_to_string(&manifest).is_ok_and(|m| m.contains("tap_menu"))
            && !dir.join(&n).join(format!("{n}.wasm")).exists()
        {
            panic!(
                "{n} declares tap_menu but has no built module; add it to scripts/ci-build-plugins.sh"
            );
        }
    }
    let mut names: Vec<String> = std::fs::read_dir(&dir)
        .expect("read plugins/")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with("trovato_") && dir.join(n).join(format!("{n}.wasm")).exists())
        .collect();
    names.sort();
    names
}

/// The status of a GET, without reading the body.
async fn status_of(app: &TestApp, cookies: &str, uri: &str) -> StatusCode {
    let request = Request::get(uri).body(Body::empty()).unwrap();
    if cookies.is_empty() {
        app.request(request).await.status()
    } else {
        app.request_with_cookies(request, cookies).await.status()
    }
}

async fn get(app: &TestApp, cookies: &str, uri: &str) -> (StatusCode, String) {
    let request = Request::get(uri).body(Body::empty()).unwrap();
    let response = if cookies.is_empty() {
        app.request(request).await
    } else {
        app.request_with_cookies(request, cookies).await
    };
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).into_owned())
}

/// Seed four items: one to publish, one to unpublish, one both, and one with no
/// schedule at all. Returns the ids with their titles, in that order. Removed when the test ends.
async fn seed_scheduled(app: &TestApp, tag: &str) -> Vec<(Uuid, String)> {
    let author = common::user_id_of(app, &{
        let name = common::username("b394author");
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        name
    })
    .await;
    let now = chrono::Utc::now().timestamp();
    let rows = [
        ("Opens soon", 0_i16, Some(now + 86_400), None),
        ("Closes soon", 1_i16, None, Some(now + 172_800)),
        (
            "Opens and closes",
            0_i16,
            Some(now + 259_200),
            Some(now + 345_600),
        ),
        ("Never scheduled", 1_i16, None, None),
    ];
    let mut out = Vec::new();
    for (title, status, publish, unpublish) in rows {
        let id = Uuid::now_v7();
        let title = format!("{title} {tag}");
        let mut fields = serde_json::Map::new();
        if let Some(p) = publish {
            fields.insert("field_publish_on".into(), p.to_string().into());
        }
        if let Some(u) = unpublish {
            fields.insert("field_unpublish_on".into(), u.to_string().into());
        }
        sqlx::query(
            "INSERT INTO item (id, type, title, fields, status, author_id, stage_id, \
                               created, changed, language) \
             VALUES ($1, 'page', $2, $3, $4, $5, $6, $7, $7, 'en')",
        )
        .bind(id)
        .bind(&title)
        .bind(serde_json::Value::Object(fields))
        .bind(status)
        .bind(author)
        .bind(Uuid::parse_str(LIVE_STAGE).unwrap())
        .bind(now)
        .execute(&app.db)
        .await
        .expect("seed a scheduled item");
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(id)
                .execute(&db)
                .await
                .ok();
        });
        out.push((id, title));
    }
    out
}

/// The administrator's Scheduled page lists the scheduled items, in the admin
/// shell, and `/gather/scheduled_items` answers 200 rather than 500.
#[test]
fn the_scheduled_page_lists_scheduled_items_for_the_holder_of_the_permission() {
    common::run_test(async {
        let app = app();
        own_plugin_rows();
        let admin = common::username("b394lister");
        let cookies = app
            .create_and_login_admin(&admin, "test-password-123", &format!("{admin}@example.com"))
            .await;
        let tag = Uuid::now_v7().simple().to_string();
        let seeded = seed_scheduled(app, &tag).await;

        let (status, html) = get(app, &cookies, "/gather/scheduled_items").await;
        assert_eq!(status, StatusCode::OK, "the gather answers: {html}");

        let (status, html) = get(app, &cookies, "/admin/content/scheduled").await;
        assert_eq!(status, StatusCode::OK, "the Scheduled page opens");
        assert!(
            html.contains(r#"id="admin-nav""#),
            "the page renders inside the admin shell"
        );
        for (_, title) in &seeded[..3] {
            assert!(html.contains(title), "the page lists {title}: {html}");
        }
        assert!(
            !html.contains(&seeded[3].1),
            "an item with no schedule is not listed"
        );
        // Ordered by publish date, then unpublish date, nulls last: the item
        // that opens first, the one that opens later, then the one that only
        // closes.
        let at = |i: usize| html.find(&seeded[i].1).expect("listed");
        assert!(
            at(0) < at(2) && at(2) < at(1),
            "ordered by publish then unpublish date"
        );
    });
}

/// Who may open it: a signed in user without `schedule publishing` gets 403
/// on the page and on the gather; an anonymous visitor is sent to log in and
/// never sees a title.
#[test]
fn the_scheduled_page_and_gather_are_closed_without_the_permission() {
    common::run_test(async {
        let app = app();
        own_plugin_rows();
        let (_id, cookies) =
            common::user_holding(app, "b394nope", &["access administration pages"]).await;
        let tag = Uuid::now_v7().simple().to_string();
        let seeded = seed_scheduled(app, &tag).await;

        for uri in ["/admin/content/scheduled", "/gather/scheduled_items"] {
            let (status, html) = get(app, &cookies, uri).await;
            assert_eq!(
                status,
                StatusCode::FORBIDDEN,
                "{uri} without the permission"
            );
            assert!(!html.contains(&seeded[0].1), "{uri} leaks no title");

            let (status, html) = get(app, "", uri).await;
            assert!(
                status == StatusCode::SEE_OTHER
                    || status == StatusCode::FOUND
                    || status == StatusCode::FORBIDDEN
                    || status == StatusCode::UNAUTHORIZED,
                "{uri} anonymous answers {status}"
            );
            assert!(
                !html.contains(&seeded[0].1),
                "{uri} anonymous leaks no title"
            );
        }
        let (status, html) = get(app, "", "/admin/content/scheduled").await;
        assert_eq!(
            status,
            StatusCode::UNAUTHORIZED,
            "an anonymous visitor to the page is refused"
        );
        assert!(
            html.contains(trovato_kernel::routes::helpers::LOGIN_REQUIRED_MESSAGE),
            "and is told to sign in"
        );
    });
}

/// The guard. Every plugin menu entry drawn under an admin section is
/// requested as an administrator; any 404 not named in [`KNOWN_UNROUTED`]
/// fails, and so does a named path that no longer answers 404.
#[test]
fn no_plugin_admin_menu_entry_answers_404_unannounced() {
    common::run_test(async {
        let app = app();
        own_plugin_rows();
        let admin = common::username("b394root");
        let cookies = app
            .create_and_login_admin(&admin, "test-password-123", &format!("{admin}@example.com"))
            .await;

        // Navigation resolves `{uid}` to the viewer's id; so does the guard.
        let admin_id = common::user_id_of(app, &admin).await.to_string();
        let mut entries: Vec<(String, String)> = app
            .state
            .menu_registry()
            .all()
            .filter(|m| m.method.eq_ignore_ascii_case("GET"))
            .filter(|m| m.parent.as_deref().is_some_and(|p| p.starts_with("/admin")))
            .map(|m| (m.path.replace("{uid}", &admin_id), m.plugin.clone()))
            .filter(|(p, _)| !p.contains('{'))
            .collect();
        entries.sort();
        entries.dedup();
        assert!(
            entries.iter().any(|(p, _)| p == "/admin/content/scheduled"),
            "the scheduled publishing entry is registered: {entries:?}"
        );

        let mut unannounced = Vec::new();
        let mut healed = Vec::new();
        for (path, plugin) in &entries {
            let status = status_of(app, &cookies, path).await;
            let known = KNOWN_UNROUTED.contains(&path.as_str());
            if status == StatusCode::NOT_FOUND && !known {
                unannounced.push(format!("{path} ({plugin})"));
            }
            if status != StatusCode::NOT_FOUND && known {
                healed.push(format!("{path} answers {status}"));
            }
        }
        let unseen: Vec<&&str> = KNOWN_UNROUTED
            .iter()
            .filter(|k| !entries.iter().any(|(p, _)| p == **k))
            .collect();
        assert!(
            unseen.is_empty(),
            "KNOWN_UNROUTED names paths no plugin registers any more; remove them: {unseen:?}"
        );
        assert!(
            unannounced.is_empty(),
            "admin menu entries answer 404 and are not in KNOWN_UNROUTED: {unannounced:?}"
        );
        assert!(
            healed.is_empty(),
            "KNOWN_UNROUTED names paths that now have a page; remove them: {healed:?}"
        );
        assert!(!KNOWN_UNROUTED.contains(&"/admin/content/scheduled"));
    });
}

/// A holder of `schedule publishing` who is no editor opens the page, and the
/// page does not widen who sees an unpublished item: the gather's own item
/// access still hides the title of an item this viewer may not view.
#[test]
fn the_page_shows_a_holder_no_unpublished_title_they_may_not_view() {
    common::run_test(async {
        let app = app();
        own_plugin_rows();
        let (_id, cookies) =
            common::user_holding(app, "b394plain", &["access administration pages", PERM]).await;
        let tag = Uuid::now_v7().simple().to_string();
        let seeded = seed_scheduled(app, &tag).await;

        let (status, html) = get(app, &cookies, "/admin/content/scheduled").await;
        assert_eq!(status, StatusCode::OK);
        // "Opens soon" and "Opens and closes" are unpublished (status 0).
        assert!(
            !html.contains(&seeded[0].1),
            "an unpublished title is hidden"
        );
        assert!(
            !html.contains(&seeded[2].1),
            "an unpublished title is hidden"
        );
    });
}

/// Run migration 002 against a copy of the row, named `id`, so the real
/// `scheduled_items` row is left alone. Returns the migrated definition and
/// display.
async fn migrate_copy(
    app: &TestApp,
    id: &str,
    definition: serde_json::Value,
    display: serde_json::Value,
) -> (serde_json::Value, serde_json::Value) {
    sqlx::query(
        "INSERT INTO gather_query (query_id, label, description, definition, display, \
                                   plugin, created, changed) \
         VALUES ($1, 'copy', '', $2, $3, 'scheduled_publishing', 0, 0)",
    )
    .bind(id)
    .bind(definition)
    .bind(display)
    .execute(&app.db)
    .await
    .expect("insert the row copy");
    let db = app.db.clone();
    let owned = id.to_string();
    common::defer_cleanup(move || async move {
        sqlx::query("DELETE FROM gather_query WHERE query_id = $1")
            .bind(owned)
            .execute(&db)
            .await
            .ok();
    });
    let sql =
        std::fs::read_to_string(common::project_root().join(
            "plugins/trovato_scheduled_publishing/migrations/002_scheduled_items_listing.sql",
        ))
        .expect("read migration 002");
    assert!(sql.contains("WHERE query_id = 'scheduled_items'"));
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql.replace(
        "WHERE query_id = 'scheduled_items'",
        &format!("WHERE query_id = '{id}'"),
    )))
    .execute(&app.db)
    .await
    .expect("run migration 002 on the copy");
    sqlx::query_as("SELECT definition, display FROM gather_query WHERE query_id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .expect("read the migrated copy")
}

/// A site that edited the row keeps its edits: the broken filter goes, the
/// site's own item type filter, sort, columns and route stay, and the gate and
/// page are still added.
#[test]
fn migration_002_keeps_a_sites_own_edits() {
    common::run_test(async {
        let app = app();
        let id = format!("b394_edited_{}", Uuid::now_v7().simple());
        let (def, display) = migrate_copy(
            app,
            &id,
            serde_json::json!({
                "base_table": "item", "item_type": null,
                "fields": [{"field_name": "title", "table_alias": null, "label": "Name"}],
                "filters": [
                    {"field": "fields->>'field_publish_on'", "operator": "is_not_null",
                     "value": null, "exposed": false, "exposed_label": null},
                    {"field": "type", "operator": "equals", "value": "page",
                     "exposed": false, "exposed_label": null}
                ],
                "sorts": [{"field": "title", "direction": "asc", "nulls": null}],
                "relationships": [], "includes": {}
            }),
            serde_json::json!({"format": "table", "items_per_page": 10,
                               "routes": [{"path": "/my/schedule", "params": []}]}),
        )
        .await;
        let filters = def["filters"].as_array().unwrap();
        assert_eq!(filters.len(), 1, "only the broken filter is removed");
        assert_eq!(filters[0]["field"], "type");
        assert_eq!(def["fields"].as_array().unwrap().len(), 1, "columns kept");
        assert_eq!(def["sorts"][0]["field"], "title", "the site's sort kept");
        assert_eq!(def["access"]["permission"], PERM);
        assert_eq!(def["filter_groups"].as_array().unwrap().len(), 1);
        assert_eq!(display["items_per_page"], 10);
        assert_eq!(display["routes"][0]["path"], "/my/schedule", "route kept");
    });
}

/// A site that fixed only the filter field by hand still gets the permission
/// gate and the page.
#[test]
fn migration_002_gates_a_row_whose_filter_was_already_fixed() {
    common::run_test(async {
        let app = app();
        let id = format!("b394_fixed_{}", Uuid::now_v7().simple());
        let (def, display) = migrate_copy(
            app,
            &id,
            serde_json::json!({
                "base_table": "item", "item_type": null, "fields": [],
                "filters": [{"field": "fields.field_publish_on", "operator": "is_not_null",
                             "value": null, "exposed": false, "exposed_label": null}],
                "sorts": [], "relationships": [], "includes": {}
            }),
            serde_json::json!({"format": "table"}),
        )
        .await;
        assert_eq!(def["access"]["permission"], PERM);
        assert_eq!(
            def["filters"].as_array().unwrap().len(),
            1,
            "own filter kept"
        );
        assert_eq!(def["filter_groups"].as_array().unwrap().len(), 0);
        assert_eq!(display["routes"][0]["path"], "/admin/content/scheduled");
    });
}
