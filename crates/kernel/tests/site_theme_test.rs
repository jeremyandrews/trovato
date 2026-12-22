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
use trovato_kernel::theme::{compile, registry, site_theme};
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

/// The same look, compiled to the same bytes.
fn assert_renders_as(now: &choice::SiteTheme, was: &choice::SiteTheme) {
    assert_eq!(now.theme, was.theme);
    assert_eq!(now.settings, was.settings);
    assert_eq!(now.body_class, was.body_class);
    assert_eq!(now.sheet.sha256, was.sheet.sha256);
    assert_eq!(
        compile::compile(&now.settings, now.palette.as_deref(), now.code),
        compile::compile(&was.settings, was.palette.as_deref(), was.code),
    );
}

/// The first read after the upgrade gives every blog with stored settings a
/// site theme of one revision built from them, and each renders exactly
/// what it rendered before, under its chosen theme and, after a switch,
/// under every other it kept settings for; a blog with none gets nothing.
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
        let mut rows = choice::read_rows(&app.db).await.unwrap();
        let before = choice::build_map(&engine.themes(), &rows);
        for row in &mut rows {
            if row.tenant_id == sheet && row.key == "theme_default" {
                row.value = json!("bolina");
            }
        }
        let before_on_bolina = choice::build_map(&engine.themes(), &rows);

        registry::load_active(&app.db, engine).await;
        registry::load_active(&app.db, engine).await;

        for blog in [logbook, sheet] {
            assert_eq!(
                revisions(app, blog).await,
                vec![(1, site_theme::CREATED_FROM_EXISTING.to_string())]
            );
            assert_renders_as(&engine.site_theme(blog), before.site(blog));
        }
        assert!(revisions(app, nothing).await.is_empty());

        save(app, sheet, "theme_default", json!("bolina")).await;
        assert_renders_as(&engine.site_theme(sheet), before_on_bolina.site(sheet));
        save(app, sheet, "theme_default", json!("foglio")).await;
        assert_renders_as(&engine.site_theme(sheet), before.site(sheet));
    });
}

/// A save by a server still on the previous release writes only the old row;
/// it becomes a revision of its own, even when a save on this release follows
/// before any read, so it is neither lost nor hidden.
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
        save(
            app,
            blog,
            "theme_settings.bolina",
            json!({ "palette": "tramonto" }),
        )
        .await;

        let notes: Vec<_> = revisions(app, blog)
            .await
            .into_iter()
            .map(|r| r.1)
            .collect();
        assert_eq!(
            notes,
            [
                "Chose bolina",
                site_theme::IMPORTED,
                "Saved the settings for bolina"
            ]
        );
        assert_eq!(live(app, blog).await.revision, 3);
        let older = sqlx::query_scalar::<_, String>(
            "SELECT files->>'theme.toml' FROM site_theme_revision \
             WHERE tenant_id = $1 AND revision = 2",
        )
        .bind(blog)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert!(older.contains("maestrale"), "{older}");
        assert_eq!(
            app.state
                .theme()
                .site_theme(blog)
                .settings
                .palette
                .as_deref(),
            Some("tramonto")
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

/// The blog has the regions it had before its look was stored as a site
/// theme: `front_regions` is the list the page, the tile form and the tiles
/// page all draw from, and a save writes no tile, so every placement stays.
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
        assert_eq!(
            engine.front_regions(blog),
            engine.regions_of(&before.site(blog).theme)
        );
    });
}

/// A save keeps the newest revisions within both limits, the count and the
/// bytes of `files`, deleting the oldest first and never the live one.
#[test]
fn a_save_keeps_the_newest_revisions_within_both_limits() {
    run_test(async {
        let app = app();
        take_turn(app).await;
        let mb = 1024 * 1024;
        // Earlier revisions as (how many, bytes of each).
        for (earlier, size) in [(site_theme::KEEP_REVISIONS, 10), (3, 6 * mb)] {
            let blog = site(app).await;
            sqlx::query(
                "INSERT INTO site_theme_revision (id, tenant_id, revision, note, files, sha256) \
                 SELECT gen_random_uuid(), $1, n, 'earlier', \
                        jsonb_build_object('theme.toml', repeat('x', $3)), repeat('0', 64) \
                 FROM generate_series(1, $2::bigint) n",
            )
            .bind(blog)
            .bind(earlier)
            .bind(size)
            .execute(&app.db)
            .await
            .unwrap();

            save(app, blog, "theme_default", json!("bolina")).await;

            let (count, bytes, oldest): (i64, i64, i64) = sqlx::query_as(
                "SELECT COUNT(*), SUM(octet_length(files::text))::bigint, MIN(revision) \
                 FROM site_theme_revision WHERE tenant_id = $1",
            )
            .bind(blog)
            .fetch_one(&app.db)
            .await
            .unwrap();
            assert!(count <= site_theme::KEEP_REVISIONS, "{count} revisions");
            assert!(bytes <= site_theme::KEEP_BYTES, "{bytes} bytes");
            assert_eq!(oldest, earlier + 2 - count, "the oldest went first");
            assert_eq!(live(app, blog).await.revision, earlier + 1);
        }
    });
}
