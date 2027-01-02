#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The kernel owns the `redirect` table (BG15w).
//!
//! The table was made only by the `trovato_redirects` plugin's migrations,
//! while the kernel's redirect service, middleware, admin screens and importer
//! read and wrote it. A kernel migration now makes it, in the shape the later
//! redirect parts need (match kind, weight, item target, origin), whether or
//! not the plugin ever ran; serving stays gated on the plugin being enabled
//! (B371). Sources are stored without a trailing slash, the root aside.
//!
//! Requires Postgres + Redis; runs in CI.

mod common;

use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test};
use serde_json::json;
use sqlx::PgPool;
use tower::ServiceExt;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, UpdateItem};
use trovato_kernel::services::redirect::{Redirect, canonicalize_source};
use trovato_kernel::tap::UserContext;
use trovato_kernel::telemetry::profile::{RequestProfile, scope as profile_scope};
use trovato_test_utils::{ScratchDb, ScratchRun};
use uuid::Uuid;

/// The plugin whose enabled state gates serving.
const PLUGIN: &str = "trovato_redirects";

/// The kernel migration that makes the table, by its description.
const KERNEL_MIGRATION: &str = "redirect_kernel_table";

/// Statements the redirect middleware ran on `main` before this change for a
/// lookup that finds nothing (the request's language, then every language).
const MISS_STATEMENTS: u32 = 2;

/// Statements it ran for a lookup that finds a row stored for the request's
/// language.
const HIT_STATEMENTS: u32 = 1;

/// A short marker no other test uses.
fn marker() -> String {
    Uuid::now_v7().simple().to_string()
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// Statements counted per request, from a subscriber installed once for this
/// binary before any app is built.
fn install_query_listener() {
    static SUBSCRIBER: std::sync::Once = std::sync::Once::new();
    SUBSCRIBER.call_once(|| {
        use tracing_subscriber::layer::SubscriberExt;
        common::set_global_subscriber(
            tracing_subscriber::registry()
                .with(trovato_kernel::telemetry::query_listener::query_listener()),
        )
        .expect("this file installs the only subscriber");
    });
}

/// The shared app with the plugin enabled and its tables made.
async fn enabled_app() -> &'static TestApp {
    install_query_listener();
    let app = common::shared_app().await;
    app.ensure_plugin_enabled(PLUGIN).await;
    common::ensure_plugin_tables(app, PLUGIN);
    app
}

/// The redirect middleware alone, inside the error page and session layers
/// as in `main.rs`, so it sees who is signed in and answers a 404 as the
/// site does.
async fn redirect_router(app: &TestApp) -> Router {
    let config = trovato_kernel::config::Config::from_env().expect("load config");
    let sessions = trovato_kernel::session::create_session_layer(
        &config.redis_url,
        tower_sessions::cookie::SameSite::Strict,
        config.runtime.cookie_secure,
    )
    .await
    .expect("session layer");
    Router::new()
        .fallback(|| async { "no redirect" })
        .layer(axum::middleware::from_fn_with_state(
            app.state.clone(),
            trovato_kernel::middleware::check_redirect,
        ))
        .layer(axum::middleware::from_fn_with_state(
            app.state.clone(),
            trovato_kernel::middleware::render_error_pages,
        ))
        .layer(sessions)
}

/// The status and `Location` of `uri` through `router`, with `cookies` (empty
/// for an anonymous visitor).
async fn follow_with(router: &Router, uri: &str, cookies: &str) -> (StatusCode, Option<String>) {
    let mut request = Request::get(uri);
    if !cookies.is_empty() {
        request = request.header(header::COOKIE, cookies);
    }
    let response = router
        .clone()
        .oneshot(request.body(Body::empty()).unwrap())
        .await
        .unwrap();
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .map(str::to_string);
    (response.status(), location)
}

/// The status and `Location` of `uri` through the redirect middleware alone,
/// as `redirect_plugin_toggle_test` drives it.
async fn follow(app: &TestApp, uri: &str) -> (StatusCode, Option<String>) {
    let router = Router::new().fallback(|| async { "no redirect" }).layer(
        axum::middleware::from_fn_with_state(
            app.state.clone(),
            trovato_kernel::middleware::check_redirect,
        ),
    );
    follow_with(&router, uri, "").await
}

/// Remove the redirect `id` when the test ends.
fn forget_redirect(pool: &PgPool, id: Uuid) {
    let pool = pool.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM redirect WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
}

/// The columns of `redirect`: name, type, nullable, default.
async fn redirect_columns(pool: &PgPool) -> Vec<(String, String, String, Option<String>)> {
    sqlx::query_as(
        "SELECT column_name::text, data_type::text, is_nullable::text, column_default::text \
         FROM information_schema.columns \
         WHERE table_schema = current_schema() AND table_name = 'redirect' ORDER BY column_name",
    )
    .fetch_all(pool)
    .await
    .unwrap()
}

/// Assert `redirect` on `pool` has every column of the design's table, the
/// unique key under the plugin's name, the item target's cascading foreign
/// key and its index.
async fn assert_full_shape(pool: &PgPool) {
    let columns = redirect_columns(pool).await;
    let column = |name: &str| {
        columns
            .iter()
            .find(|c| c.0 == name)
            .unwrap_or_else(|| panic!("redirect has no column {name}: {columns:?}"))
            .clone()
    };
    for (name, kind) in [
        ("id", "uuid"),
        ("source", "character varying"),
        ("destination", "character varying"),
        ("status_code", "smallint"),
        ("language", "character varying"),
        ("created", "bigint"),
        ("tenant_id", "uuid"),
    ] {
        let (_, data_type, nullable, _) = column(name);
        assert_eq!(data_type, kind, "{name}");
        assert_eq!(nullable, "NO", "{name} is NOT NULL");
    }
    for (name, kind) in [
        ("match_kind", "smallint"),
        ("weight", "integer"),
        ("origin", "smallint"),
    ] {
        let (_, data_type, nullable, default) = column(name);
        assert_eq!(data_type, kind, "{name}");
        assert_eq!(nullable, "NO", "{name} is NOT NULL");
        assert_eq!(default.as_deref(), Some("0"), "{name} defaults to 0");
    }
    let (_, data_type, nullable, _) = column("target_item_id");
    assert_eq!(data_type, "uuid");
    assert_eq!(nullable, "YES", "target_item_id is optional");

    let unique: Option<String> = sqlx::query_scalar(
        "SELECT pg_get_constraintdef(oid) FROM pg_constraint \
         WHERE conrelid = 'redirect'::regclass AND conname = 'uq_redirect_tenant_source_language'",
    )
    .fetch_optional(pool)
    .await
    .unwrap();
    assert_eq!(
        unique.as_deref(),
        Some("UNIQUE (tenant_id, source, language)"),
        "the unique key, under the plugin's name"
    );

    let foreign: Option<(String, String)> = sqlx::query_as(
        "SELECT confrelid::regclass::text, confdeltype::text FROM pg_constraint \
         WHERE conrelid = 'redirect'::regclass AND contype = 'f' \
           AND conkey = ARRAY[(SELECT attnum FROM pg_attribute \
                               WHERE attrelid = 'redirect'::regclass \
                                 AND attname = 'target_item_id')]",
    )
    .fetch_optional(pool)
    .await
    .unwrap();
    assert_eq!(
        foreign,
        Some(("item".to_string(), "c".to_string())),
        "target_item_id references item and cascades on delete"
    );

    let indexed: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_index i JOIN pg_attribute a \
             ON a.attrelid = i.indrelid AND a.attnum = i.indkey[0] \
          WHERE i.indrelid = 'redirect'::regclass AND a.attname = 'target_item_id' \
            AND i.indisvalid)",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(indexed, "an index leads with target_item_id");
}

/// On a database where `trovato_redirects` never ran, the kernel's migrations
/// alone make the table in its whole shape and the kernel's service stores
/// and finds a redirect in it; enabling the plugin afterwards applies its
/// migrations cleanly (its `004` adds a constraint the table already has) and
/// the middleware then serves the row.
#[test]
fn the_kernel_makes_the_table_and_the_plugin_then_serves_it() {
    run_test(async {
        install_query_listener();
        trovato_test_utils::env::load_dotenv();
        let db = common::migrated_db::migrated_scratch_db("bg15w_fresh").await;
        let pool = db.pool().clone();
        let ran: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM plugin_migration WHERE plugin = $1")
                .bind(PLUGIN)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(ran, 0, "the plugin has never run here");

        assert_full_shape(&pool).await;

        let source = format!("/bg15w-fresh/{}", marker());
        let created = Redirect::create(&pool, &source, "/bg15w-fresh-new", 301, "")
            .await
            .expect("the kernel stores a redirect without the plugin");
        let defaults: (i16, i32, Option<Uuid>, i16) = sqlx::query_as(
            "SELECT match_kind, weight, target_item_id, origin FROM redirect WHERE id = $1",
        )
        .bind(created.id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert_eq!(
            defaults,
            (0, 0, None, 0),
            "an exact redirect made by a person"
        );
        let found = Redirect::find_by_source(&pool, &source, "")
            .await
            .unwrap()
            .expect("and finds it");
        assert_eq!(found.id, created.id);

        // Enable the plugin: its migrations, then its state.
        let dir = common::project_root().join("plugins").join(PLUGIN);
        let info =
            trovato_kernel::plugin::PluginInfo::parse(&dir.join(format!("{PLUGIN}.info.toml")))
                .expect("parse the manifest");
        trovato_kernel::plugin::status::install_plugin(&pool, PLUGIN, "1.0.0")
            .await
            .unwrap();
        trovato_kernel::plugin::migration::run_plugin_migrations(&pool, PLUGIN, &info, &dir)
            .await
            .expect("the plugin's migrations apply over the kernel's table");
        let applied: Vec<String> = sqlx::query_scalar(
            "SELECT migration FROM plugin_migration WHERE plugin = $1 ORDER BY migration",
        )
        .bind(PLUGIN)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(
            applied.len(),
            info.migrations.files.len(),
            "every migration of the plugin ran: {applied:?}"
        );
        assert_full_shape(&pool).await;

        let url = db.url();
        db.keep_until_exit().await;
        drop(pool);
        let app = TestApp::with_config(|config| config.database_url = url).await;
        app.state.set_plugin_enabled(PLUGIN, true);
        assert_eq!(
            follow(&app, &source).await,
            (
                StatusCode::MOVED_PERMANENTLY,
                Some("/bg15w-fresh-new".to_string())
            ),
            "the enabled plugin serves the row the kernel stored"
        );
    });
}

/// A redirect whose target is an item answers that item's alias, follows a
/// change of it, answers 404 to a visitor who may not view the item (never
/// its alias), and goes with the item.
#[test]
fn a_redirect_to_an_item_follows_its_alias_and_who_may_view_it() {
    run_test(async {
        let app = enabled_app().await;
        let m = marker();
        let (author, author_cookies) =
            common::user_holding(app, "bg15w_author", &["view own unpublished content"]).await;
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                .bind(author)
                .execute(&pool)
                .await;
        });
        app.ensure_conference_type().await;
        let item = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: "conference".to_string(),
                    title: format!("BG15w target {m}"),
                    author_id: author,
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(common::with_conference_dates(json!({}))),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: None,
                },
                &admin(),
            )
            .await
            .expect("create the item")
            .id;
        let state = app.state.clone();
        defer_cleanup(move || async move {
            let _ = state.items().delete(item, &admin()).await;
        });
        let first = format!("/bg15w-page-{m}");
        let alias = app
            .state
            .aliases()
            .create(trovato_kernel::models::CreateUrlAlias {
                source: format!("/item/{item}"),
                alias: first.clone(),
                language: Some("en".to_string()),
                stage_id: Some(LIVE_STAGE_ID),
            })
            .await
            .expect("alias the item");
        let pool = app.db.clone();
        let alias_id = alias.id;
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM url_alias WHERE id = $1")
                .bind(alias_id)
                .execute(&pool)
                .await;
        });

        let redirect = Uuid::now_v7();
        let source = format!("/bg15w-to-item/{m}");
        forget_redirect(&app.db, redirect);
        sqlx::query(
            "INSERT INTO redirect (id, source, destination, status_code, language, created, \
             target_item_id) VALUES ($1, $2, '', 301, '', 0, $3)",
        )
        .bind(redirect)
        .bind(&source)
        .bind(item)
        .execute(&app.db)
        .await
        .expect("a redirect to the item");

        let router = redirect_router(app).await;
        assert_eq!(
            follow_with(&router, &source, "").await,
            (StatusCode::MOVED_PERMANENTLY, Some(first.clone())),
            "the item's alias"
        );

        let second = format!("/bg15w-moved-{m}");
        app.state
            .aliases()
            .update(
                alias_id,
                trovato_kernel::models::UpdateUrlAlias {
                    source: None,
                    alias: Some(second.clone()),
                    language: None,
                    stage_id: None,
                },
            )
            .await
            .expect("move the alias")
            .expect("the alias is there");
        assert_eq!(
            follow_with(&router, &source, "").await,
            (StatusCode::MOVED_PERMANENTLY, Some(second.clone())),
            "the item's new alias, through the cached row"
        );

        app.state
            .items()
            .update(
                item,
                UpdateItem {
                    title: None,
                    status: Some(0),
                    promote: None,
                    sticky: None,
                    fields: None,
                    log: None,
                    stage_id: None,
                    author_id: None,
                    created: None,
                },
                &admin(),
            )
            .await
            .expect("unpublish the item")
            .expect("the item is there");
        let (status, location) = follow_with(&router, &source, "").await;
        assert_eq!(
            (status, location),
            (StatusCode::NOT_FOUND, None),
            "an anonymous visitor learns nothing of an unpublished item's alias"
        );
        assert_eq!(
            follow_with(&router, &source, &author_cookies).await,
            (StatusCode::MOVED_PERMANENTLY, Some(second.clone())),
            "its author may view it, and is sent to it"
        );

        assert!(
            app.state.items().delete(item, &admin()).await.unwrap(),
            "delete the item"
        );
        let left: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM redirect WHERE id = $1")
            .bind(redirect)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(left, 0, "the redirect went with its item");
    });
}

/// A row of match kind 2 (pattern, written by a later part) is never what the
/// exact lookup answers.
#[test]
fn a_pattern_row_is_never_served_by_the_exact_lookup() {
    run_test(async {
        let app = enabled_app().await;
        let source = format!("/bg15w-pattern/{}", marker());
        let id = Uuid::now_v7();
        forget_redirect(&app.db, id);
        sqlx::query(
            "INSERT INTO redirect (id, source, destination, status_code, language, created, \
             match_kind) VALUES ($1, $2, '/bg15w-pattern-new', 301, '', 0, 2)",
        )
        .bind(id)
        .bind(&source)
        .execute(&app.db)
        .await
        .expect("a pattern row");
        assert!(
            Redirect::find_by_source(&app.db, &source, "")
                .await
                .unwrap()
                .is_none(),
            "the exact lookup does not find it"
        );
        assert_eq!(
            follow(app, &source).await,
            (StatusCode::OK, None),
            "nor does the middleware serve it"
        );
    });
}

/// A database just before the kernel's redirect migration, with the table as
/// the plugin made it: a copy of one that the first caller migrates.
async fn before_the_kernel_table(label: &str) -> ScratchDb {
    static TEMPLATE: tokio::sync::OnceCell<(ScratchRun, String)> =
        tokio::sync::OnceCell::const_new();
    let (run, template) = TEMPLATE
        .get_or_init(|| async {
            let run = ScratchRun::begin_scratch_run().await;
            let db = ScratchDb::create(&run.scratch_label("bg15w_template")).await;
            migrate_kernel_to_before(db.pool(), KERNEL_MIGRATION).await;
            let dir = common::project_root().join("plugins").join(PLUGIN);
            let info =
                trovato_kernel::plugin::PluginInfo::parse(&dir.join(format!("{PLUGIN}.info.toml")))
                    .expect("parse the manifest");
            trovato_kernel::plugin::migration::run_plugin_migrations(
                db.pool(),
                PLUGIN,
                &info,
                &dir,
            )
            .await
            .expect("the plugin makes its table");
            (run, db.keep_until_exit().await)
        })
        .await;
    ScratchDb::create_from_template(&run.scratch_label(label), template).await
}

/// Run the kernel's migrations on `pool` up to, not including, `stop`.
async fn migrate_kernel_to_before(pool: &PgPool, stop: &str) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let mut migrator = sqlx::migrate::Migrator::new(dir.as_path())
        .await
        .expect("read the migrations");
    let first = migrator
        .migrations
        .iter()
        .find(|m| m.description.replace(' ', "_") == stop)
        .map(|m| m.version)
        .unwrap_or_else(|| panic!("no kernel migration named {stop}"));
    migrator.migrations = migrator
        .migrations
        .iter()
        .filter(|m| m.version < first)
        .cloned()
        .collect();
    migrator.run(pool).await.expect("migrate to before it");
}

/// The rows the plugin's table held, written before the kernel's migration:
/// id, source, language, created.
fn slash_rows() -> Vec<(Uuid, &'static str, &'static str, i64)> {
    let id = |n: u128| Uuid::from_u128((0x1b15 << 112) | n);
    vec![
        (id(1), "/bg15w-dup", "", 100),
        (id(2), "/bg15w-dup/", "", 300),
        (id(3), "/bg15w-dup//", "", 200),
        (id(4), "/bg15w-dup/", "it", 50),
        (id(5), "/bg15w-solo/", "", 10),
        (id(6), "/", "", 10),
        (id(7), "/bg15w-query/?a=1", "", 10),
        (id(8), "/bg15w-query?b=/x/", "", 10),
        // A tie on `created`: the higher id is kept.
        (id(9), "/bg15w-tie", "", 500),
        (id(10), "/bg15w-tie/", "", 500),
    ]
}

/// The migration rewrites each source without its trailing slash (the root
/// aside, and a slash in a query kept); where two rows of a site and language
/// then collide, the newest stays and the others go.
#[test]
fn the_migration_folds_sources_that_differ_by_a_trailing_slash() {
    run_test(async {
        install_query_listener();
        let db = before_the_kernel_table("bg15w_slash").await;
        let pool = db.pool().clone();
        for (id, source, language, created) in slash_rows() {
            sqlx::query(
                "INSERT INTO redirect (id, source, destination, status_code, language, created) \
                 VALUES ($1, $2, '/bg15w-somewhere', 301, $3, $4)",
            )
            .bind(id)
            .bind(source)
            .bind(language)
            .bind(created)
            .execute(&pool)
            .await
            .expect("a row as the plugin stored it");
        }

        trovato_kernel::db::run_migrations(&pool)
            .await
            .expect("the kernel's migrations, this one among them");
        assert_full_shape(&pool).await;

        let rows: Vec<(Uuid, String, String, i16, i32, Option<Uuid>, i16)> = sqlx::query_as(
            "SELECT id, source, language, match_kind, weight, target_item_id, origin \
             FROM redirect ORDER BY id",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        let ids = |n: u128| Uuid::from_u128((0x1b15 << 112) | n);
        let kept: Vec<(Uuid, &str, &str)> = rows
            .iter()
            .map(|r| (r.0, r.1.as_str(), r.2.as_str()))
            .collect();
        assert_eq!(
            kept,
            vec![
                (ids(2), "/bg15w-dup", ""),
                (ids(4), "/bg15w-dup", "it"),
                (ids(5), "/bg15w-solo", ""),
                (ids(6), "/", ""),
                (ids(7), "/bg15w-query?a=1", ""),
                (ids(8), "/bg15w-query?b=/x/", ""),
                (ids(10), "/bg15w-tie", ""),
            ],
            "one row per source and language, the newest"
        );
        for row in &rows {
            assert_eq!(
                (row.3, row.4, row.5, row.6),
                (0, 0, None, 0),
                "an existing row is an exact redirect made by a person: {row:?}"
            );
        }
        drop(pool);
        drop(db);
    });
}

/// A source written with a trailing slash is stored without it; the root
/// stays the root.
#[test]
fn a_new_source_is_stored_without_its_trailing_slash() {
    run_test(async {
        let app = enabled_app().await;
        let m = marker();
        let created = Redirect::create(&app.db, &format!("/bg15w-old-{m}/"), "/new", 301, "")
            .await
            .expect("create");
        forget_redirect(&app.db, created.id);
        assert_eq!(created.source, format!("/bg15w-old-{m}"));
        assert_eq!(
            canonicalize_source(&format!("/bg15w-old-{m}//?b=2&a=1")).unwrap(),
            format!("/bg15w-old-{m}?a=1&b=2")
        );
        assert_eq!(canonicalize_source("/").unwrap(), "/");
        assert_eq!(canonicalize_source("/?q=node/1").unwrap(), "/?q=node%2F1");

        // A request with the slash finds the row stored without it.
        assert_eq!(
            follow(app, &format!("/bg15w-old-{m}/")).await,
            (StatusCode::MOVED_PERMANENTLY, Some("/new".to_string()))
        );
    });
}

/// How many statements one request through the redirect middleware ran.
async fn statements_of(app: &TestApp, uri: &str) -> (u32, Vec<String>, StatusCode) {
    let profile = Arc::new(RequestProfile::new(None, true));
    let (status, _) = profile_scope(profile.clone(), follow(app, uri)).await;
    let snapshot = profile.snapshot();
    (snapshot.queries, snapshot.statements, status)
}

/// A lookup through the middleware, missed and hit, runs as many statements
/// as it did before the table gained its new columns.
#[test]
fn a_lookup_runs_as_many_statements_as_before() {
    run_test(async {
        let app = enabled_app().await;
        let m = marker();
        let (missed, statements, status) =
            statements_of(app, &format!("/bg15w-count-miss/{m}")).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(missed, MISS_STATEMENTS, "a miss: {statements:#?}");

        let source = format!("/bg15w-count-hit/{m}");
        let language = app.state.default_language();
        let created = Redirect::create(&app.db, &source, "/bg15w-count-new", 301, &language)
            .await
            .expect("create");
        forget_redirect(&app.db, created.id);
        let (hit, statements, status) = statements_of(app, &source).await;
        assert_eq!(status, StatusCode::MOVED_PERMANENTLY);
        assert_eq!(hit, HIT_STATEMENTS, "a hit: {statements:#?}");
    });
}

/// The plan of `sql` (with `binds` text parameters) with sequential scans
/// off, so the plan shows whether an index can serve it at all: the tables
/// the suite leaves are far too small for the planner to choose one.
async fn plan_of(pool: &PgPool, sql: &str, binds: &[&str]) -> String {
    let mut tx = pool.begin().await.unwrap();
    sqlx::raw_sql("SET LOCAL enable_seqscan = off; SET LOCAL enable_bitmapscan = off")
        .execute(&mut *tx)
        .await
        .unwrap();
    let mut query = sqlx::query_scalar::<_, serde_json::Value>(sqlx::AssertSqlSafe(format!(
        "EXPLAIN (FORMAT JSON) {sql}"
    )));
    for bind in binds {
        query = query.bind(*bind);
    }
    let plan = query.fetch_one(&mut *tx).await.unwrap();
    tx.rollback().await.unwrap();
    plan.to_string()
}

/// The exact lookup, as a site's request runs it, is a probe of the unique
/// index; removing an item finds the redirects that target it through the
/// target's index. On a database of the kernel's migrations alone, where the
/// plugin's own two indexes (on `source` and on `language`), which the
/// planner may take instead on a table this small, are absent.
#[test]
fn the_exact_lookup_and_the_item_delete_use_their_indexes() {
    run_test(async {
        install_query_listener();
        let db = common::migrated_db::migrated_scratch_db("bg15w_plans").await;
        let pool = db.pool().clone();
        let site = trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
        for n in 0..3 {
            sqlx::query(
                "INSERT INTO redirect (source, destination, language) VALUES ($1, '/x', '')",
            )
            .bind(format!("/bg15w-plan/{n}"))
            .execute(&pool)
            .await
            .unwrap();
        }
        let lookup = format!(
            "SELECT id FROM redirect WHERE source = $1 AND language = $2 \
             AND match_kind = 0 AND tenant_id = '{site}'::uuid ORDER BY created DESC LIMIT 1"
        );
        let plan = plan_of(&pool, &lookup, &["/bg15w-explain", ""]).await;
        assert!(
            plan.contains("uq_redirect_tenant_source_language"),
            "the exact lookup probes the unique index: {plan}"
        );

        // A redirect to an item of the database's own, then the statement
        // `ON DELETE CASCADE` runs for each item removed, as Postgres's
        // referential trigger writes it: EXPLAIN of the item's own DELETE
        // does not show the trigger's statement.
        let item = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, created, changed) \
             SELECT $1, (SELECT type FROM item_type ORDER BY type LIMIT 1), 'BG15w plan', \
                    '00000000-0000-0000-0000-000000000000', 0, 0",
        )
        .bind(item)
        .execute(&pool)
        .await
        .expect("an item");
        sqlx::query(
            "INSERT INTO redirect (source, destination, language, target_item_id) \
             VALUES ('/bg15w-plan/item', '', '', $1)",
        )
        .bind(item)
        .execute(&pool)
        .await
        .expect("a redirect to it");
        let cascade =
            "DELETE FROM ONLY public.redirect WHERE $1::uuid OPERATOR(pg_catalog.=) target_item_id";
        let plan = plan_of(&pool, cascade, &[&item.to_string()]).await;
        assert!(
            plan.contains("idx_redirect_target_item"),
            "the cascade from an item finds its redirects by index: {plan}"
        );

        // And the item's own delete takes that index: its scans, counted
        // before and after, on a database nothing else uses.
        let scans = |pool: PgPool| async move {
            sqlx::query_scalar::<_, i64>(
                "SELECT idx_scan FROM pg_stat_user_indexes \
                 WHERE indexrelname = 'idx_redirect_target_item'",
            )
            .fetch_one(&pool)
            .await
            .unwrap()
        };
        let before = scans(pool.clone()).await;
        let mut conn = pool.acquire().await.unwrap();
        sqlx::raw_sql("SET enable_seqscan = off; SET enable_bitmapscan = off")
            .execute(&mut *conn)
            .await
            .unwrap();
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item)
            .execute(&mut *conn)
            .await
            .expect("delete the item");
        sqlx::raw_sql(
            "RESET enable_seqscan; RESET enable_bitmapscan; SELECT pg_stat_force_next_flush()",
        )
        .execute(&mut *conn)
        .await
        .unwrap();
        drop(conn);
        let left: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM redirect WHERE target_item_id = $1")
                .bind(item)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(left, 0, "the redirect went with its item");
        let after = scans(pool.clone()).await;
        assert!(
            after > before,
            "deleting the item scanned idx_redirect_target_item ({before} then {after})"
        );
        drop(pool);
        drop(db);
    });
}

/// `trovato import` of one redirect on `app`: the warnings of its report.
async fn import_one(app: &TestApp, line: serde_json::Value) -> Vec<String> {
    let text = format!("{line}\n");
    let report = trovato_kernel::import::import(&app.state, text.as_bytes(), false)
        .await
        .expect("the import");
    assert_eq!(report.of("redirect").created, 1, "{report:?}");
    report.warnings
}

/// The import's warning that nothing it stored is served.
fn is_unserved_warning(warning: &str) -> bool {
    warning.contains("redirect")
        && warning.contains("not served")
        && warning.contains("trovato plugin enable trovato_redirects")
}

/// Imported without the plugin, redirects are stored, and the report says once
/// that none is served until the plugin is enabled, and how; with the plugin
/// enabled it says nothing of the kind.
#[test]
fn an_import_without_the_plugin_stores_the_redirects_and_says_so() {
    run_test(async {
        install_query_listener();
        // An app of its own: the plugin is switched off in this app's state
        // only, which no other test shares.
        let app = TestApp::new().await;
        app.state.set_plugin_enabled(PLUGIN, false);
        let id = Uuid::now_v7();
        forget_redirect(&app.db, id);
        let source = format!("/bg15w-import-off/{}", id.simple());
        let warnings = import_one(
            &app,
            json!({"type": "redirect", "id": id, "source": source,
                   "destination": "/bg15w-import-new", "created": 1_420_070_400}),
        )
        .await;
        let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM redirect WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(stored, 1, "stored without the plugin");
        let unserved: Vec<&String> = warnings.iter().filter(|w| is_unserved_warning(w)).collect();
        assert_eq!(unserved.len(), 1, "one warning: {warnings:?}");
        assert!(unserved[0].contains('1'), "it counts them: {}", unserved[0]);

        let app = enabled_app().await;
        let id = Uuid::now_v7();
        forget_redirect(&app.db, id);
        let warnings = import_one(
            app,
            json!({"type": "redirect", "id": id,
                   "source": format!("/bg15w-import-on/{}", id.simple()),
                   "destination": "/bg15w-import-new", "created": 1_420_070_400}),
        )
        .await;
        assert!(
            !warnings.iter().any(|w| is_unserved_warning(w)),
            "no such warning with the plugin enabled: {warnings:?}"
        );
    });
}

/// `trovato import` reads the new keys, and reads a record without them as
/// an exact redirect made by a person.
#[test]
fn an_import_reads_the_new_keys_and_their_defaults() {
    run_test(async {
        let app = enabled_app().await;
        let m = marker();
        app.ensure_conference_type().await;
        let item = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: "conference".to_string(),
                    title: format!("BG15w import target {m}"),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(common::with_conference_dates(json!({}))),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: None,
                },
                &admin(),
            )
            .await
            .expect("create the item")
            .id;
        let state = app.state.clone();
        defer_cleanup(move || async move {
            let _ = state.items().delete(item, &admin()).await;
        });

        let (plain, targeted) = (Uuid::now_v7(), Uuid::now_v7());
        forget_redirect(&app.db, plain);
        forget_redirect(&app.db, targeted);
        import_one(
            app,
            json!({"type": "redirect", "id": plain,
                   "source": format!("/bg15w-import-plain/{m}/"),
                   "destination": "/bg15w-import-new", "created": 1_420_070_400}),
        )
        .await;
        import_one(
            app,
            json!({"type": "redirect", "id": targeted,
                   "source": format!("/bg15w-import-item/{m}"),
                   "destination": "", "target_item_id": item, "weight": 3, "origin": 1,
                   "match_kind": 0, "created": 1_420_070_400}),
        )
        .await;

        let row = |id: Uuid| {
            let pool = app.db.clone();
            async move {
                sqlx::query_as::<_, (String, String, i16, i32, Option<Uuid>, i16)>(
                    "SELECT source, destination, match_kind, weight, target_item_id, origin \
                     FROM redirect WHERE id = $1",
                )
                .bind(id)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        assert_eq!(
            row(plain).await,
            (
                format!("/bg15w-import-plain/{m}"),
                "/bg15w-import-new".to_string(),
                0,
                0,
                None,
                0
            )
        );
        assert_eq!(
            row(targeted).await,
            (
                format!("/bg15w-import-item/{m}"),
                String::new(),
                0,
                3,
                Some(item),
                1
            )
        );
    });
}

/// A published `conference` item on `app` by `author`, removed when the test
/// ends.
async fn published_item(app: &TestApp, title: &str, author: Uuid) -> Uuid {
    app.ensure_conference_type().await;
    let item = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: "conference".to_string(),
                title: title.to_string(),
                author_id: author,
                status: Some(1),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(common::with_conference_dates(json!({}))),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            },
            &admin(),
        )
        .await
        .expect("create the item")
        .id;
    let state = app.state.clone();
    defer_cleanup(move || async move {
        let _ = state.items().delete(item, &admin()).await;
    });
    item
}

/// A redirect stored for `source` straight into the table, as a row written
/// before this change or by a later part may be, removed when the test ends.
async fn stored_redirect(
    pool: &PgPool,
    source: &str,
    destination: &str,
    target: Option<Uuid>,
) -> Uuid {
    let id = Uuid::now_v7();
    forget_redirect(pool, id);
    sqlx::query(
        "INSERT INTO redirect (id, source, destination, status_code, language, created, \
         target_item_id) VALUES ($1, $2, $3, 301, '', 0, $4)",
    )
    .bind(id)
    .bind(source)
    .bind(destination)
    .bind(target)
    .execute(pool)
    .await
    .expect("store the redirect");
    id
}

/// A destination that differs from its source only by a trailing slash is a
/// loop now that `/old/` is looked up as `/old`: the writers refuse it, also
/// two hops away, and a row stored before the change is not served rather
/// than sending a visitor round in a circle.
#[test]
fn a_redirect_to_its_own_source_with_a_slash_is_a_loop() {
    run_test(async {
        let app = enabled_app().await;
        let m = marker();
        let redirects = app.state.redirects();
        let own = format!("/bg15w-self-{m}");
        let refused = redirects
            .create(&own, &format!("{own}/"), 301, "")
            .await
            .expect_err("a redirect to its own source with a slash is refused");
        assert!(format!("{refused:#}").contains("loop"), "{refused:#}");

        let (a, b) = (format!("/bg15w-a-{m}"), format!("/bg15w-b-{m}"));
        let first = redirects.create(&a, &b, 301, "").await.expect("a to b");
        forget_redirect(&app.db, first.id);
        let refused = redirects
            .create(&format!("{b}/"), &format!("{a}/"), 301, "")
            .await
            .expect_err("b back to a, slashes aside, is refused");
        assert!(format!("{refused:#}").contains("loop"), "{refused:#}");

        let old = format!("/bg15w-old-loop-{m}");
        stored_redirect(&app.db, &old, &format!("{old}/"), None).await;
        assert_eq!(
            follow(app, &old).await,
            (StatusCode::OK, None),
            "a stored row that would answer its own request is not served"
        );
        assert_eq!(
            follow(app, &format!("{old}/")).await,
            (StatusCode::OK, None)
        );
    });
}

/// A redirect to an item is edited through the destination the form and the
/// API show for it, the item's own address: saved unchanged it keeps its
/// item, and any other destination replaces the item and is what is served.
/// Its answer tells every cache to ask again; an ordinary redirect's does not
/// change.
#[test]
fn a_redirect_to_an_item_is_edited_through_the_items_address() {
    run_test(async {
        let app = enabled_app().await;
        let m = marker();
        let item = published_item(app, &format!("BG15w edit target {m}"), Uuid::nil()).await;
        let source = format!("/bg15w-edit-item/{m}");
        let id = stored_redirect(&app.db, &source, "", Some(item)).await;
        let shown = Redirect::find_by_id(&app.db, id)
            .await
            .unwrap()
            .expect("the redirect")
            .shown_destination();
        assert_eq!(shown, format!("/item/{item}"));

        let redirects = app.state.redirects();
        let kept = redirects
            .update(id, &source, &shown, 302, "")
            .await
            .expect("save it unchanged")
            .expect("the redirect is there");
        assert_eq!(
            (
                kept.destination.as_str(),
                kept.target_item_id,
                kept.status_code
            ),
            ("", Some(item), 302),
            "it keeps its item"
        );
        let router = redirect_router(app).await;
        let response = router
            .clone()
            .oneshot(Request::get(&source).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::FOUND);
        assert_eq!(
            response
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("private, no-cache"),
            "a redirect decided per request is not reused unasked"
        );

        let elsewhere = format!("/bg15w-edit-elsewhere-{m}");
        let moved = redirects
            .update(id, &source, &elsewhere, 301, "")
            .await
            .expect("send it elsewhere")
            .expect("the redirect is there");
        assert_eq!(
            (moved.destination.as_str(), moved.target_item_id),
            (elsewhere.as_str(), None),
            "the new destination replaces the item"
        );
        let response = router
            .clone()
            .oneshot(Request::get(&source).body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::MOVED_PERMANENTLY);
        assert_eq!(
            response
                .headers()
                .get(header::LOCATION)
                .and_then(|v| v.to_str().ok()),
            Some(elsewhere.as_str()),
            "and is what is served"
        );
        assert!(
            response.headers().get(header::CACHE_CONTROL).is_none(),
            "an ordinary redirect's answer is unchanged"
        );
    });
}

/// A dry run without the plugin stores nothing, and its warning says what it
/// would store rather than that it stored it.
#[test]
fn a_dry_run_import_without_the_plugin_says_what_it_would_store() {
    run_test(async {
        install_query_listener();
        let app = TestApp::new().await;
        app.state.set_plugin_enabled(PLUGIN, false);
        let id = Uuid::now_v7();
        forget_redirect(&app.db, id);
        let line = json!({"type": "redirect", "id": id,
                          "source": format!("/bg15w-import-dry/{}", id.simple()),
                          "destination": "/bg15w-import-new", "created": 1_420_070_400});
        let text = format!("{line}\n");
        let report = trovato_kernel::import::import(&app.state, text.as_bytes(), true)
            .await
            .expect("the dry run");
        let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM redirect WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(stored, 0, "a dry run stores nothing");
        let unserved: Vec<&String> = report
            .warnings
            .iter()
            .filter(|w| is_unserved_warning(w))
            .collect();
        assert_eq!(unserved.len(), 1, "one warning: {:?}", report.warnings);
        assert!(
            unserved[0].starts_with("1 redirect would be stored,"),
            "{}",
            unserved[0]
        );
    });
}

/// An import into one site refuses a redirect to another site's item, in the
/// words it refuses an item that does not exist, so it tells nothing of
/// another site's items.
#[test]
fn an_import_refuses_an_item_of_another_site() {
    run_test(async {
        let app = enabled_app().await;
        let m = marker();
        let theirs = published_item(app, &format!("BG15w other site {m}"), Uuid::nil()).await;
        let site = Uuid::now_v7();
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(site)
            .bind(format!("bg15w_{}", site.simple()))
            .execute(&app.db)
            .await
            .expect("a site");
        let pool = app.db.clone();
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM redirect WHERE tenant_id = $1")
                .bind(site)
                .execute(&pool)
                .await;
            let _ = sqlx::query("DELETE FROM tenant WHERE id = $1")
                .bind(site)
                .execute(&pool)
                .await;
        });
        let record = Uuid::now_v7();
        forget_redirect(&app.db, record);
        let refusal = |target: Uuid| {
            let line = json!({"type": "redirect", "id": record,
                              "source": format!("/bg15w-import-foreign/{m}"),
                              "destination": "", "target_item_id": target,
                              "created": 1_420_070_400});
            let state = app.state.clone();
            async move {
                let text = format!("{line}\n");
                let error = trovato_kernel::tenant_scope::scope(
                    trovato_kernel::tenant_scope::Scope {
                        tenant: site,
                        network_host: false,
                    },
                    trovato_kernel::import::import(&state, text.as_bytes(), false),
                )
                .await
                .expect_err("the import is refused");
                format!("{error:#}").replace(&target.to_string(), "<id>")
            }
        };
        let foreign = refusal(theirs).await;
        assert!(foreign.contains("names no item of this site"), "{foreign}");
        assert_eq!(
            foreign,
            refusal(Uuid::now_v7()).await,
            "another site's item is refused as a missing one is"
        );
        let stored: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM redirect WHERE tenant_id = $1")
            .bind(site)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(stored, 0, "nothing was stored on the site");
    });
}
