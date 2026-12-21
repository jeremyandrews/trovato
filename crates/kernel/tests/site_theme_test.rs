#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The site theme store (themes part (o1), `docs/design/themes.md`, "The site
//! theme (part (o))"): each blog's look is one theme with a revision for every
//! save, created from the settings a blog already has, and the theme map is
//! built from the live revision.
//!
//! Requires Postgres + Redis. Builds its own app over the shipped themes,
//! once for the file.

mod common;

use common::{TestApp, defer_cleanup, run_test};
use serde_json::{Value, json};
use trovato_kernel::theme::choice::{self, Writer};
use trovato_kernel::theme::{registry, site_theme};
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
                    config.themes_dirs = vec![root.join("themes")];
                })
                .await
            })
        })
        .join()
        .expect("site theme test app init thread panicked")
    })
}

/// Take the turn every theme test binary takes: `themes_offered`, which a
/// save checks, is shared with them.
async fn take_turn(app: &'static TestApp) {
    common::hold_across_processes(&app.db, "theme_test:site_config_theme_keys").await;
    registry::load_active(&app.db, app.state.theme()).await;
}

/// A bare site, removed with its rows when the test ends.
async fn site(app: &'static TestApp) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
        .bind(id)
        .bind(format!("site-theme-{}", id.simple()))
        .execute(&app.db)
        .await
        .unwrap();
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(id).execute(&db).await;
        }
    });
    id
}

/// A save through the customise screen's path.
async fn save(app: &TestApp, tenant: Uuid, key: &str, value: Value) {
    choice::write(
        &app.db,
        app.state.theme(),
        tenant,
        Writer::SiteRole,
        key,
        value,
    )
    .await
    .unwrap_or_else(|e| panic!("{key}: {e}"));
}

/// Rows as a release before the site theme wrote them: straight to
/// `site_config`, telling no server, in one transaction, so no rebuild in
/// another process records half of them.
async fn legacy_rows(app: &TestApp, tenant: Uuid, rows: &[(&str, Value)]) {
    let mut tx = app.db.begin().await.unwrap();
    for (key, value) in rows {
        sqlx::query(
            "INSERT INTO site_config (tenant_id, key, value, updated) VALUES ($1, $2, $3, NOW()) \
             ON CONFLICT (tenant_id, key) DO UPDATE SET value = EXCLUDED.value",
        )
        .bind(tenant)
        .bind(key)
        .bind(value)
        .execute(&mut *tx)
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
}

async fn revisions(app: &TestApp, tenant: Uuid) -> Vec<(i64, String)> {
    sqlx::query_as(
        "SELECT revision, note FROM site_theme_revision WHERE tenant_id = $1 ORDER BY revision",
    )
    .bind(tenant)
    .fetch_all(&app.db)
    .await
    .unwrap()
}

async fn live(app: &TestApp, tenant: Uuid) -> site_theme::Revision {
    site_theme::live(&app.db, tenant)
        .await
        .unwrap()
        .expect("a live revision")
}

#[test]
fn a_first_save_creates_the_site_theme_with_one_revision() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let blog = site(app).await;
        assert!(site_theme::live(&app.db, blog).await.unwrap().is_none());

        save(app, blog, "theme_default", json!("bolina")).await;

        assert_eq!(revisions(app, blog).await.len(), 1);
        let first = live(app, blog).await;
        assert_eq!(first.revision, 1);
        assert_eq!(first.base_theme.as_deref(), Some("bolina"));
        assert!(first.files.contains_key(site_theme::THEME_TOML));
    });
}

#[test]
fn a_second_save_adds_a_revision_and_moves_the_live_pointer() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let blog = site(app).await;
        save(app, blog, "theme_default", json!("bolina")).await;
        let first = live(app, blog).await;

        save(
            app,
            blog,
            "theme_settings.bolina",
            json!({ "palette": "maestrale", "density": "airy" }),
        )
        .await;

        assert_eq!(revisions(app, blog).await.len(), 2);
        let second = live(app, blog).await;
        assert_eq!(second.revision, 2);
        assert_ne!(second.sha256, first.sha256);
        assert_eq!(
            app.state
                .theme()
                .site_theme(blog)
                .settings
                .palette
                .as_deref(),
            Some("maestrale"),
            "the map reads the live revision"
        );
        let kept = site_theme::revision(&app.db, blog, first.id)
            .await
            .unwrap()
            .expect("the first revision is kept");
        assert_eq!((kept.files, kept.sha256), (first.files, first.sha256));
    });
}

#[test]
fn an_earlier_revision_cannot_be_changed() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let blog = site(app).await;
        save(app, blog, "theme_default", json!("bolina")).await;
        let first = live(app, blog).await;

        for update in [
            "UPDATE site_theme_revision SET note = 'changed' WHERE id = $1",
            "UPDATE site_theme_revision SET files = '{}'::jsonb WHERE id = $1",
            "UPDATE site_theme_revision SET revision = revision + 10 WHERE id = $1",
        ] {
            let refused = sqlx::query(update).bind(first.id).execute(&app.db).await;
            assert!(refused.is_err(), "{update} was allowed");
        }
        let after = site_theme::revision(&app.db, blog, first.id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!((after.note, after.files), (first.note, first.files));
    });
}

/// The first read after the upgrade gives every blog with stored settings a
/// site theme of one revision built from them, and each renders exactly
/// what it rendered before; a blog with none gets nothing.
#[test]
fn existing_settings_become_one_revision_per_blog_and_compile_to_the_same_bytes() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let engine = app.state.theme();
        let (logbook, sheet, nothing) = (site(app).await, site(app).await, site(app).await);
        legacy_rows(
            app,
            logbook,
            &[
                ("theme_default", json!("bolina")),
                (
                    "theme_settings.bolina",
                    json!({ "v": 1, "values": {
                        "palette": "tramonto", "density": "airy", "mystery": 1 } }),
                ),
            ],
        )
        .await;
        legacy_rows(
            app,
            sheet,
            &[
                ("theme_default", json!("foglio")),
                (
                    "theme_settings.foglio",
                    json!({ "v": 1, "values": { "palette": "seppia", "post_list": "full" } }),
                ),
                (
                    "theme_settings.bolina",
                    json!({ "v": 1, "values": { "custom_palette": {
                        "page": "#fff8e7", "text": "#2b2118", "accent": "#b5451b" } } }),
                ),
            ],
        )
        .await;
        let rows = choice::read_rows(&app.db).await.unwrap();
        let before = choice::build_map(&engine.themes(), &rows);

        registry::load_active(&app.db, engine).await;
        registry::load_active(&app.db, engine).await;

        for blog in [logbook, sheet] {
            assert_eq!(
                revisions(app, blog).await,
                vec![(1, site_theme::CREATED_FROM_EXISTING.to_string())]
            );
            let (was, now) = (before.site(blog), engine.site_theme(blog));
            assert_eq!(now.theme, was.theme);
            assert_eq!(now.settings, was.settings);
            assert_eq!(now.body_class, was.body_class);
            assert_eq!(now.sheet.sha256, was.sheet.sha256);
            assert_eq!(
                trovato_kernel::theme::compile::compile(
                    &now.settings,
                    now.palette.as_deref(),
                    now.code
                ),
                trovato_kernel::theme::compile::compile(
                    &was.settings,
                    was.palette.as_deref(),
                    was.code
                ),
            );
        }
        assert!(revisions(app, nothing).await.is_empty());
    });
}

/// A save by a server still on the previous release writes only the old row;
/// the next read records it as a revision, so it is neither lost nor hidden.
#[test]
fn an_older_servers_save_becomes_a_new_revision() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let blog = site(app).await;
        save(app, blog, "theme_default", json!("bolina")).await;

        legacy_rows(
            app,
            blog,
            &[(
                "theme_settings.bolina",
                json!({ "v": 1, "values": { "palette": "maestrale" } }),
            )],
        )
        .await;
        registry::load_active(&app.db, app.state.theme()).await;

        assert_eq!(
            revisions(app, blog).await.last(),
            Some(&(2, site_theme::IMPORTED.to_string()))
        );
        assert_eq!(
            app.state
                .theme()
                .site_theme(blog)
                .settings
                .palette
                .as_deref(),
            Some("maestrale")
        );
    });
}

#[test]
fn another_blogs_revision_is_not_found_by_its_id() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let (mine, theirs) = (site(app).await, site(app).await);
        save(app, mine, "theme_default", json!("bolina")).await;
        save(app, theirs, "theme_default", json!("foglio")).await;
        let their_revision = live(app, theirs).await.id;

        assert!(
            site_theme::revision(&app.db, mine, their_revision)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            site_theme::revision(&app.db, theirs, their_revision)
                .await
                .unwrap()
                .is_some()
        );
    });
}

/// The blog renders with its base theme's regions whether or not its look
/// is stored as a site theme, so the tile form offers the same regions and
/// every placement stays where it was.
#[test]
fn the_site_theme_keeps_its_base_themes_regions() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let engine = app.state.theme();
        let blog = site(app).await;
        legacy_rows(app, blog, &[("theme_default", json!("bolina"))]).await;
        let rows = choice::read_rows(&app.db).await.unwrap();
        let before = choice::build_map(&engine.themes(), &rows);

        save(
            app,
            blog,
            "theme_settings.bolina",
            json!({ "sidebar": "right" }),
        )
        .await;

        assert_eq!(engine.site_theme(blog).theme, before.site(blog).theme);
        assert_eq!(engine.front_regions(blog), engine.regions_of("bolina"));
    });
}
