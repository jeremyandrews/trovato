#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A theme's `[[tiles]]`: placed on a site the first time it uses the theme,
//! and never placed again, so a tile the owner moved stays where they put it
//! and a tile they removed stays removed across theme switches.
//!
//! The fixture theme `tests/fixtures/bg46b_themes/handbook` places the three
//! docs tiles. The site is made for the test and removed with everything on
//! it.
//!
//! Requires Postgres + Redis.

mod common;

use common::{TestApp, defer_cleanup, run_test};
use serde_json::json;
use trovato_kernel::config_storage::yaml;
use trovato_kernel::theme::choice::{self, Writer};
use trovato_kernel::theme::registry;
use uuid::Uuid;

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let root = common::project_root();
                TestApp::with_config(|config| {
                    config.templates_dirs = vec![root.join("templates")];
                    config.themes_dirs =
                        vec![root.join("crates/kernel/tests/fixtures/bg46b_themes")];
                })
                .await
            })
        })
        .join()
        .expect("app init thread panicked")
    })
}

/// A site of its own, removed with its tiles and settings when the test ends.
async fn site(app: &TestApp) -> Uuid {
    let suffix = &Uuid::now_v7().simple().to_string()[16..];
    let owner = format!("bg46b-{suffix}");
    app.create_test_user(&owner, "test-password-123", &format!("{owner}@example.com"))
        .await;
    let owner_id = common::user_id_of(app, &owner).await;
    let tenant = trovato_kernel::services::tenant_service::create_site(
        &app.db,
        "Handbook site",
        &format!("handbook-{suffix}"),
        owner_id,
        Some("bg46b.invalid"),
        None,
        None,
    )
    .await
    .expect("create site")
    .tenant
    .id;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM tile WHERE tenant_id = $1",
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM users WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
        }
        let _ = sqlx::query("DELETE FROM users WHERE name = $1")
            .bind(&owner)
            .execute(&db)
            .await;
    });
    tenant
}

async fn use_theme(app: &TestApp, tenant: Uuid, theme: &str) {
    choice::write(
        &app.db,
        app.state.theme(),
        tenant,
        Writer::NetworkAdmin,
        "theme_default",
        json!(theme),
    )
    .await
    .unwrap_or_else(|e| panic!("use {theme}: {e:?}"));
}

/// The site's tiles but the standard menus': machine name, region and config,
/// by name.
async fn tiles(app: &TestApp, tenant: Uuid) -> Vec<(String, String, serde_json::Value)> {
    sqlx::query_as(
        "SELECT machine_name, region, config FROM tile WHERE tenant_id = $1 \
         AND id <> md5($1::text || ':' || machine_name)::uuid ORDER BY machine_name",
    )
    .bind(tenant)
    .fetch_all(&app.db)
    .await
    .unwrap()
}

#[test]
fn a_theme_places_its_tiles_once_and_never_undoes_the_owner() {
    run_test(async {
        let app = app();
        // The theme keys are shared with the other theme test binaries.
        common::hold_across_processes(&app.db, "theme_test:site_config_theme_keys").await;
        registry::load_active(&app.db, app.state.theme()).await;
        let tenant = site(app).await;

        use_theme(app, tenant, "handbook").await;
        let docs = |display: &str| json!({ "menu_name": "docs", "display": display });
        assert_eq!(
            tiles(app, tenant).await,
            vec![
                (
                    "docs_contents".into(),
                    "sidebar_second".into(),
                    docs("page_contents")
                ),
                (
                    "docs_pager".into(),
                    "content_bottom".into(),
                    docs("docs_pager")
                ),
                ("docs_tree".into(), "sidebar".into(), docs("docs_tree")),
            ]
        );

        // The owner moves the pager and removes the contents.
        for sql in [
            "UPDATE tile SET region = 'sidebar' WHERE tenant_id = $1 AND machine_name = 'docs_pager'",
            "DELETE FROM tile WHERE tenant_id = $1 AND machine_name = 'docs_contents'",
        ] {
            sqlx::query(sql)
                .bind(tenant)
                .execute(&app.db)
                .await
                .unwrap();
        }
        use_theme(app, tenant, "stock").await;
        use_theme(app, tenant, "handbook").await;
        assert_eq!(
            tiles(app, tenant).await,
            vec![
                ("docs_pager".into(), "sidebar".into(), docs("docs_pager")),
                ("docs_tree".into(), "sidebar".into(), docs("docs_tree")),
            ]
        );
    });
}

/// trovato.rs's theme gives its site a language switcher of two languages. On
/// a network where another site was given a tile of the same name, the site's
/// own still leaves in an export and comes back with an import, its languages
/// with it, and the other site's is not touched.
#[test]
fn a_placed_language_switcher_keeps_its_languages_through_config() {
    run_test(async {
        let app = app();
        let theme = registry::discover(&[common::project_root().join("themes")])
            .into_iter()
            .find(|t| t.machine_name == "trovato_rs")
            .expect("trovato_rs");
        let (tenant, other) = (site(app).await, site(app).await);
        for id in [tenant, other] {
            trovato_kernel::theme::default_tiles::place(&app.db, id, &theme.tiles)
                .await
                .expect("place the theme's tiles");
        }
        let switcher = |tenant: Uuid| async move {
            tiles(app, tenant)
                .await
                .into_iter()
                .find(|(name, _, _)| name == "language_switcher")
                .expect("a language switcher")
                .2
        };
        let chosen = json!({ "languages": ["en", "it"] });
        assert_eq!(switcher(tenant).await, chosen);

        let machine: String = sqlx::query_scalar("SELECT machine_name FROM tenant WHERE id = $1")
            .bind(tenant)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let scope = trovato_kernel::config_storage::site::scope(&app.db, &machine)
            .await
            .expect("the site's scope");
        let storage = app.config_storage().as_ref();
        let exported = tempfile::tempdir().unwrap();
        trovato_kernel::tenant_scope::scope(
            scope,
            yaml::export_config(storage, &app.db, exported.path(), false),
        )
        .await
        .expect("export the site");
        let id: Uuid = sqlx::query_scalar(
            "SELECT id FROM tile WHERE tenant_id = $1 AND machine_name = 'language_switcher'",
        )
        .bind(tenant)
        .fetch_one(&app.db)
        .await
        .unwrap();
        let file = format!("tile.{id}.yml");
        let text = std::fs::read_to_string(exported.path().join(&file)).expect("the tile's file");
        assert!(
            text.contains("config:\n  languages:\n  - en\n  - it\n"),
            "{text}"
        );

        // Imported over a tile with no choice, as setup.sh of trovato.rs does.
        sqlx::query("UPDATE tile SET config = '{}' WHERE id = $1")
            .bind(id)
            .execute(&app.db)
            .await
            .unwrap();
        let set = tempfile::tempdir().unwrap();
        std::fs::write(set.path().join(&file), &text).unwrap();
        trovato_kernel::tenant_scope::scope(
            scope,
            yaml::import_config(storage, &app.db, set.path(), false),
        )
        .await
        .expect("a site's own tile imports whatever another site named its own");
        assert_eq!(switcher(tenant).await, chosen);
        assert_eq!(switcher(other).await, chosen);
    });
}
