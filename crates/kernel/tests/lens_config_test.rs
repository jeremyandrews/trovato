#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The `lens` config entity (B478c): imported from a config set, it orders
//! and labels the fields the item page draws; a file it refuses writes
//! nothing; a stored configuration that stops parsing is disabled and the
//! type draws its generated default, never an error page.
//!
//! Requires Postgres and Redis.

mod common;

use std::path::PathBuf;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, run_test, shared_app};
use trovato_kernel::config_storage::yaml::import_config;
use trovato_kernel::models::{CreateItem, Item};
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

/// The probe types, one per test, as the tests run at once: each declares its
/// fields in an order that is not alphabetical.
const IMPORTED_TYPE: &str = "lens_cfg_imported";
const REFUSED_TYPE: &str = "lens_cfg_refused";
const BROKEN_TYPE: &str = "lens_cfg_broken";

/// A directory for a test's config files, removed on drop.
struct TempConfigDir(PathBuf);

impl TempConfigDir {
    fn new() -> Self {
        let path =
            std::env::temp_dir().join(format!("trovato_lens_cfg_{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn write(&self, filename: &str, contents: &str) {
        std::fs::write(self.0.join(filename), contents).unwrap();
    }
}

impl Drop for TempConfigDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// The probe type, with its items and lens configuration removed when the
/// test ends.
async fn put_type(app: &TestApp, item_type: &'static str) {
    app.cleanup_content_type_on_exit(item_type);
    let pool = app.db.clone();
    // Registered after the type's cleanup so it runs first.
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(item_type)
            .execute(&pool)
            .await;
        let _ = trovato_kernel::display::store::delete(&pool, item_type, "full").await;
    });
    let fields = vec![
        FieldDefinition::new("field_zeta", FieldType::Text { max_length: None }).label("Zeta"),
        FieldDefinition::new("field_alpha", FieldType::Integer).label("Alpha"),
        FieldDefinition::new("field_mid", FieldType::Text { max_length: None }).label("Mid"),
    ];
    let settings = serde_json::json!({ "fields": serde_json::to_value(fields).unwrap() });
    app.state
        .content_types()
        .replace(item_type, "Lens probe", None, settings)
        .await
        .expect("create the content type");
    // A run that stopped before its cleanup left a configuration behind.
    let _ = trovato_kernel::display::store::delete(&app.db, item_type, "full").await;
}

/// A published probe item, deleted when the test ends.
async fn put_item(app: &TestApp, item_type: &str, author_id: Uuid) -> Item {
    let item = Item::create(
        &app.db,
        CreateItem {
            item_type: item_type.to_string(),
            title: format!("b478c lens {}", Uuid::now_v7().simple()),
            author_id,
            status: Some(1),
            promote: None,
            sticky: None,
            fields: Some(serde_json::json!({
                "field_zeta": "z",
                "field_alpha": 7,
                "field_mid": "m",
            })),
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

/// The item page's fields, by name, in the order drawn.
async fn drawn_fields(app: &TestApp, id: Uuid) -> (Vec<String>, String) {
    let response = app
        .request(
            Request::get(format!("/item/{id}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 4_000_000)
        .await
        .unwrap();
    let html = String::from_utf8_lossy(&bytes).to_string();
    let names = html
        .match_indices("<div class=\"field field-")
        .map(|(i, m)| {
            let rest = &html[i + m.len()..];
            rest[..rest.find('"').unwrap()].to_string()
        })
        .collect();
    (names, html)
}

#[test]
fn an_imported_lens_orders_and_labels_the_item_page() {
    run_test(async {
        let app = shared_app().await;
        put_type(app, IMPORTED_TYPE).await;
        let (author, _) = common::user_holding(app, "b478cl", &["access content"]).await;
        let item = put_item(app, IMPORTED_TYPE, author).await;

        // No configuration: the generated default, the type's field order.
        let (names, _) = drawn_fields(app, item.id).await;
        assert_eq!(names, ["field_zeta", "field_alpha", "field_mid"]);

        // A configuration from a config set: mid first with no label, then
        // zeta; alpha is not listed, so not drawn.
        let dir = TempConfigDir::new();
        dir.write(
            &format!("lens.{IMPORTED_TYPE}.full.yml"),
            &format!(
                "item_type: {IMPORTED_TYPE}\nlens: full\nfields:\n  - field: field_mid\n    label: hidden\n  - field: field_zeta\n"
            ),
        );
        import_config(app.state.config_storage().as_ref(), &app.db, &dir.0, false)
            .await
            .expect("import the lens configuration");

        let (names, html) = drawn_fields(app, item.id).await;
        assert_eq!(names, ["field_mid", "field_zeta"]);
        assert!(
            html.contains("<div class=\"field field-field_mid\">m</div>"),
            "a hidden label leaves the value: {html}"
        );
        assert!(
            html.contains(
                "<div class=\"field field-field_zeta\"><strong class=\"field__label\">Zeta:</strong> z</div>"
            ),
            "{html}"
        );

        // It is a config entity like any other: it loads back as imported.
        let loaded = app
            .state
            .config_storage()
            .load("lens", &format!("{IMPORTED_TYPE}.full"))
            .await
            .expect("load the lens entity")
            .expect("the lens entity exists");
        let trovato_kernel::config_storage::ConfigEntity::Lens(lens) = loaded else {
            panic!("not a lens entity: {loaded:?}");
        };
        let fields: Vec<&str> = lens.fields.iter().map(|f| f.field.as_str()).collect();
        assert_eq!(fields, ["field_mid", "field_zeta"]);
        assert_eq!(
            lens.fields[0].label,
            trovato_kernel::display::lens::LabelPosition::Hidden
        );
    });
}

#[test]
fn a_lens_naming_a_field_the_type_lacks_is_refused_and_writes_nothing() {
    run_test(async {
        let app = shared_app().await;
        put_type(app, REFUSED_TYPE).await;
        let dir = TempConfigDir::new();
        let file = format!("lens.{REFUSED_TYPE}.full.yml");
        dir.write(
            &file,
            &format!("item_type: {REFUSED_TYPE}\nlens: full\nfields:\n  - field: field_gone\n"),
        );
        let err = import_config(app.state.config_storage().as_ref(), &app.db, &dir.0, false)
            .await
            .expect_err("the import is refused");
        let message = format!("{err:#}");
        assert!(message.contains("field_gone"), "{message}");
        let stored: i64 =
            sqlx::query_scalar("SELECT count(*) FROM lens_config WHERE item_type = $1")
                .bind(REFUSED_TYPE)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(stored, 0, "nothing was written");
    });
}

#[test]
fn a_stored_lens_that_no_longer_parses_is_disabled_and_the_default_draws() {
    run_test(async {
        let app = shared_app().await;
        put_type(app, BROKEN_TYPE).await;
        let (author, _) = common::user_holding(app, "b478cl", &["access content"]).await;
        let item = put_item(app, BROKEN_TYPE, author).await;

        // A row an older or newer release wrote, which this one cannot read.
        sqlx::query(
            "INSERT INTO lens_config (item_type, lens, config, changed) VALUES ($1, 'full', $2, 1)",
        )
        .bind(BROKEN_TYPE)
        .bind(serde_json::json!({ "fields": [{ "field": "field_mid" }], "spacing": "wide" }))
        .execute(&app.db)
        .await
        .expect("store a configuration this release cannot read");
        trovato_kernel::display::store::reload(&app.db)
            .await
            .expect("a broken row never fails a reload");

        let (names, _) = drawn_fields(app, item.id).await;
        assert_eq!(
            names,
            ["field_zeta", "field_alpha", "field_mid"],
            "the type draws its generated default"
        );
    });
}
