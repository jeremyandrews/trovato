#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A plugin's `tap_item_view` string is cleaned before the item page prints
//! it (B478c).
//!
//! The view output of a plugin reached the item template as it came, printed
//! with `| safe`: a plugin could put a `<script>` or an `onclick` on every item
//! page. It is now cleaned with `Policy::Display`, its JSON-LD blocks parsed
//! and printed again so they cannot close their element.
//!
//! The fixture `test_view_output` answers, for items of type
//! `test_view_output` only, with a script, an inline handler, a
//! `javascript:` link and a JSON-LD block beside markup a page may keep.
//!
//! Requires Postgres, Redis and the fixture's `.wasm` (built by CI before the
//! test job).

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, run_test};
use trovato_kernel::models::{CreateItem, Item};
use uuid::Uuid;

const PLUGIN: &str = "test_view_output";
const VIEW_TYPE: &str = "test_view_output";

/// Held while the fixture plugin is enabled for an app to load it, so two
/// runs of this binary never disable it under each other.
const FIXTURE_LOCK: i64 = 0x_B478_C000_0001;

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app()))
            .join()
            .expect("view output app init thread panicked")
    })
}

/// Enable the fixture, build an app that loads it, and disable it again so no
/// other app built later loads it.
async fn build_app() -> TestApp {
    trovato_test_utils::env::load_dotenv();
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&database_url).await;
    let pool = sqlx::PgPool::connect(&database_url)
        .await
        .expect("connect for fixture setup");
    let mut lock = pool.begin().await.expect("begin fixture lock");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(FIXTURE_LOCK)
        .execute(&mut *lock)
        .await
        .expect("take the fixture lock");
    trovato_kernel::plugin::status::install_plugin(&pool, PLUGIN, "1.0.0")
        .await
        .unwrap_or_else(|e| panic!("failed to install '{PLUGIN}': {e:#}"));

    let app = TestApp::with_config(|config| {
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
    })
    .await;

    sqlx::query("UPDATE plugin_status SET status = 0 WHERE name = $1")
        .bind(PLUGIN)
        .execute(&pool)
        .await
        .expect("disable the fixture plugin");
    lock.commit().await.expect("release the fixture lock");
    pool.close().await;
    app
}

/// The fixture's type, removed with its items when the test ends.
async fn put_type(app: &TestApp) {
    app.cleanup_content_type_on_exit(VIEW_TYPE);
    let pool = app.db.clone();
    // Registered second so it runs first: the type cannot go while items of
    // it exist.
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(VIEW_TYPE)
            .execute(&pool)
            .await;
    });
    let settings = serde_json::json!({
        "fields": [{
            "field_name": "field_note",
            "field_type": { "Text": { "max_length": null } },
            "label": "Note",
            "required": false,
            "cardinality": 1,
            "settings": {}
        }],
        "title_label": "Title"
    });
    app.state
        .content_types()
        .replace(VIEW_TYPE, "View output probe", None, settings)
        .await
        .expect("create the content type");
}

/// A published item of the fixture's type, deleted when the test ends.
async fn put_item(app: &TestApp, author_id: Uuid) -> Item {
    let item = Item::create(
        &app.db,
        CreateItem {
            item_type: VIEW_TYPE.to_string(),
            title: format!("b478c view output {}", Uuid::now_v7().simple()),
            author_id,
            status: Some(1),
            promote: None,
            sticky: None,
            fields: Some(serde_json::json!({ "field_note": "A note" })),
            stage_id: None,
            language: None,
            log: None,
        },
    )
    .await
    .expect("create item");
    let pool = app.db.clone();
    let id = item.id;
    common::defer_cleanup(move || async move {
        let _ = Item::delete(&pool, id).await;
    });
    item
}

/// The `<article>` of an item page.
fn article(html: &str) -> &str {
    let start = html.find("<article class=\"item").expect("an item article");
    let end = html[start..]
        .find("</article>")
        .map_or(html.len(), |e| start + e);
    &html[start..end]
}

/// **B478c.** A plugin's view output reaches the page cleaned: no script, no
/// inline handler, no `javascript:` link, a relation the policy does not know
/// dropped; its markup, data attribute, safe link and structured data kept.
#[test]
fn a_plugins_view_output_is_cleaned_before_the_page_prints_it() {
    run_test(async {
        let app = app();
        put_type(app).await;
        let (author_id, _) = common::user_holding(app, "b478cv", &["access content"]).await;
        let item = put_item(app, author_id).await;

        let response = app
            .request(
                Request::get(format!("/item/{}", item.id))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(response.into_body(), 4_000_000)
            .await
            .unwrap();
        let html = String::from_utf8_lossy(&bytes).to_string();
        let article = article(&html);

        // The plugin answered: its kept markup is on the page.
        assert!(
            article.contains(r#"<div class="view-probe" data-probe="kept">"#),
            "{article}"
        );
        assert!(
            article.contains(r#"<a href="/about" rel="next">good</a>"#),
            "{article}"
        );
        // Nothing that runs survives.
        assert!(!article.contains("steal()"), "{article}");
        assert!(!article.contains("onclick"), "{article}");
        assert!(!article.contains("javascript:"), "{article}");
        assert!(!article.contains("<script>"), "{article}");
        // The structured data survives, printed from its parsed value with
        // its markup characters as JSON escapes.
        assert!(
            article.contains(
                r#"<script type="application/ld+json">{"@type":"Thing","name":"a \u003cb\u003e \u0026 c"}</script>"#
            ),
            "{article}"
        );
        // The item's own field is drawn through the plan as before.
        assert!(
            article.contains(
                r#"<div class="field field-field_note"><strong class="field__label">Note:</strong> A note</div>"#
            ),
            "{article}"
        );
    });
}
