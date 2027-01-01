#![allow(clippy::unwrap_used, clippy::expect_used)]
// `FieldType::File` is deprecated for new fields; its values work for all of 1.x,
// and these tests are what hold that.
#![allow(deprecated)]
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
    read_stored_lenses(app).await;
}

/// Read the lenses as they are stored now. Another process's run of the same test
/// (the flake gate's other lane) saved a lens of this type and removed it again;
/// this process learns of that from a generation bump up to 250 ms later, and a
/// delete here that removed nothing reloaded nothing.
async fn read_stored_lenses(app: &TestApp) {
    trovato_kernel::display::store::reload(&app.db)
        .await
        .expect("reload the lens configurations");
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
        static TURN: common::SiteLock = common::SiteLock::new(
            "lens_config_test:an_imported_lens_orders_and_labels_the_item_page",
        );
        TURN.hold().await;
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
        static TURN: common::SiteLock = common::SiteLock::new(
            "lens_config_test:a_lens_naming_a_field_the_type_lacks_is_refused_and_writes_nothing",
        );
        TURN.hold().await;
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
            sqlx::query_scalar("SELECT count(*) FROM site_lens_config WHERE item_type = $1")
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
        static TURN: common::SiteLock = common::SiteLock::new(
            "lens_config_test:a_stored_lens_that_no_longer_parses_is_disabled_and_the_default_draws",
        );
        TURN.hold().await;
        let app = shared_app().await;
        put_type(app, BROKEN_TYPE).await;
        let (author, _) = common::user_holding(app, "b478cl", &["access content"]).await;
        let item = put_item(app, BROKEN_TYPE, author).await;

        // A row an older or newer release wrote, which this one cannot read.
        sqlx::query(
            "INSERT INTO site_lens_config (tenant_id, item_type, lens, config, changed) \
             VALUES ($3, $1, 'full', $2, 1)",
        )
        .bind(BROKEN_TYPE)
        .bind(serde_json::json!({ "fields": [{ "field": "field_mid" }], "spacing": "wide" }))
        .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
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

/// A chain of three types: `a` and `b` reference the next, `c` holds a file.
const CHAIN_A: &str = "lens_cfg_chain_a";
const CHAIN_B: &str = "lens_cfg_chain_b";
const CHAIN_C: &str = "lens_cfg_chain_c";

/// `name` with `fields`, removed with its items and lens when the test ends.
async fn put_chain_type(app: &TestApp, name: &'static str, fields: Vec<FieldDefinition>) {
    app.cleanup_content_type_on_exit(name);
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(name)
            .execute(&pool)
            .await;
        let _ = trovato_kernel::display::store::delete(&pool, name, "full").await;
    });
    let settings = serde_json::json!({ "fields": serde_json::to_value(fields).unwrap() });
    app.state
        .content_types()
        .replace(name, "Lens chain", None, settings)
        .await
        .expect("create the content type");
    read_stored_lenses(app).await;
}

/// A published item, deleted when the test ends.
async fn put_chain_item(
    app: &TestApp,
    item_type: &str,
    author_id: Uuid,
    fields: serde_json::Value,
) -> Item {
    let item = Item::create(
        &app.db,
        CreateItem {
            item_type: item_type.to_string(),
            title: format!("{item_type} {}", Uuid::now_v7().simple()),
            author_id,
            status: Some(1),
            promote: None,
            sticky: None,
            fields: Some(fields),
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

/// An item two references below the page, drawn through a lens, shows its
/// file as on its own page: its files are resolved like the page's.
#[test]
fn a_file_two_lenses_down_is_drawn() {
    run_test(async {
        static TURN: common::SiteLock =
            common::SiteLock::new("lens_config_test:a_file_two_lenses_down_is_drawn");
        TURN.hold().await;
        let app = shared_app().await;
        put_chain_type(
            app,
            CHAIN_C,
            vec![FieldDefinition::new("field_doc", FieldType::File).label("Doc")],
        )
        .await;
        for (name, target) in [(CHAIN_B, CHAIN_C), (CHAIN_A, CHAIN_B)] {
            put_chain_type(
                app,
                name,
                vec![
                    FieldDefinition::new("field_next", FieldType::RecordReference(target.into()))
                        .label("Next"),
                ],
            )
            .await;
        }
        let (author, _) = common::user_holding(app, "b478cc", &["access content"]).await;

        let file = Uuid::now_v7();
        let storage = app.state.config_storage().clone();
        common::defer_cleanup(move || async move {
            let _ = storage.delete("file", &file.to_string()).await;
        });
        app.state
            .config_storage()
            .save(&trovato_kernel::config_storage::ConfigEntity::File(
                trovato_kernel::config_storage::ConfigFile {
                    id: file,
                    filename: "chain-guide.pdf".to_string(),
                    filemime: "application/pdf".to_string(),
                    alt_text: None,
                    path: String::new(),
                    uri: None,
                    public_path: None,
                    data: Some(
                        b"%PDF-1.4\n%\xe2\xe3\xcf\xd3\n1 0 obj<<>>endobj\ntrailer<<>>\n%%EOF\n"
                            .to_vec(),
                    ),
                },
            ))
            .await
            .expect("save the file");

        // Saved as a config set saves it, which records the file it names.
        let c_id = Uuid::now_v7();
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = Item::delete(&pool, c_id).await;
        });
        app.state
            .config_storage()
            .save(&trovato_kernel::config_storage::ConfigEntity::Item(
                trovato_kernel::config_storage::ConfigItem {
                    id: c_id,
                    item_type: CHAIN_C.to_string(),
                    title: "Chain end".to_string(),
                    language: "en".to_string(),
                    status: 1,
                    fields: serde_json::json!({ "field_doc": file.to_string() }),
                    promote: false,
                    sticky: false,
                    created: 1_773_480_413,
                    changed: 1_773_480_413,
                    comment_mode: None,
                },
            ))
            .await
            .expect("save the chain's last item");
        let b = put_chain_item(
            app,
            CHAIN_B,
            author,
            serde_json::json!({ "field_next": [c_id.to_string()] }),
        )
        .await;
        let a = put_chain_item(
            app,
            CHAIN_A,
            author,
            serde_json::json!({ "field_next": [b.id.to_string()] }),
        )
        .await;

        let dir = TempConfigDir::new();
        for name in [CHAIN_A, CHAIN_B] {
            dir.write(
                &format!("lens.{name}.full.yml"),
                &format!(
                    "item_type: {name}\nlens: full\nfields:\n  - field: field_next\n    look: reference_lens\n"
                ),
            );
        }
        import_config(app.state.config_storage().as_ref(), &app.db, &dir.0, false)
            .await
            .expect("import the lens configurations");

        let (_, html) = drawn_fields(app, a.id).await;
        assert!(html.contains("chain-guide.pdf</a>"), "{html}");
    });
}

const META_PAGE: &str = "lens_cfg_meta";
const META_TARGET: &str = "lens_cfg_meta_target";

/// A saved `full` lens draws what the page loads for it: the item's own
/// created and changed dates, the category term a category look names, and
/// a referenced item's dates through the lens it is drawn with.
#[test]
fn the_item_page_draws_its_dates_its_terms_and_a_target_s_dates() {
    run_test(async {
        static TURN: common::SiteLock = common::SiteLock::new(
            "lens_config_test:the_item_page_draws_its_dates_its_terms_and_a_target_s_dates",
        );
        TURN.hold().await;
        let app = shared_app().await;
        put_chain_type(app, META_TARGET, Vec::new()).await;
        let page_fields = vec![
            FieldDefinition::new("field_tags", FieldType::CategoryReference("tags".into()))
                .label("Tags"),
            FieldDefinition::new("field_ref", FieldType::RecordReference(META_TARGET.into()))
                .label("Related"),
        ];
        put_chain_type(app, META_PAGE, page_fields.clone()).await;
        let (author, _) = common::user_holding(app, "b478d_meta", &["access content"]).await;

        let category = format!("b478d_meta_{}", &Uuid::now_v7().simple().to_string()[20..]);
        sqlx::query("INSERT INTO category (id, label) VALUES ($1, 'Harbour topics')")
            .bind(&category)
            .execute(&app.db)
            .await
            .unwrap();
        let pool = app.db.clone();
        let category_id = category.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM category WHERE id = $1")
                .bind(&category_id)
                .execute(&pool)
                .await;
        });
        let term = app
            .state
            .categories()
            .create_tag(trovato_kernel::models::CreateTag {
                category_id: category.clone(),
                label: "Regattas".to_string(),
                description: None,
                slug: None,
                weight: Some(0),
                parent_ids: None,
            })
            .await
            .unwrap();

        let target = put_chain_item(app, META_TARGET, author, serde_json::json!({})).await;
        let page = put_chain_item(
            app,
            META_PAGE,
            author,
            serde_json::json!({
                "field_tags": [term.id.to_string()],
                "field_ref": [target.id.to_string()],
            }),
        )
        .await;

        let config: trovato_kernel::display::lens::LensConfig =
            serde_json::from_value(serde_json::json!({
                "fields": [
                    { "field": "title", "look": "title" },
                    { "field": "created", "look": "date_iso" },
                    { "field": "changed", "look": "date_iso" },
                    { "field": "field_tags", "look": "category_label" },
                    { "field": "field_ref", "look": "reference_lens", "settings": { "lens": "summary" } }
                ]
            }))
            .unwrap();
        let saved =
            trovato_kernel::display::store::save(&app.db, META_PAGE, "full", &config, &page_fields)
                .await
                .expect("save the lens configuration");
        assert!(saved.is_ok(), "{saved:?}");

        let (names, html) = drawn_fields(app, page.id).await;
        assert!(
            names.iter().any(|n| n.ends_with(" field-created")),
            "{names:?}"
        );
        assert!(
            names.iter().any(|n| n.ends_with(" field-changed")),
            "{names:?}"
        );
        let iso = |ts: i64| {
            chrono::DateTime::from_timestamp(ts, 0)
                .unwrap()
                .format("%Y-%m-%d")
                .to_string()
        };
        assert!(html.contains(&iso(page.created)), "{html}");
        assert!(html.contains("Regattas"), "the readable term: {html}");
        // The target, drawn through `summary`, shows its own date.
        assert!(
            html.contains("field--look-date field-created"),
            "the target's date: {html}"
        );
    });
}

const SEARCH_TYPE: &str = "lens_cfg_search";

/// A `search_result` lens a site builder gave an item field draws that
/// field's value on the search page, for the result's own item; the
/// generated lens draws no field.
#[test]
fn a_search_result_lens_draws_the_fields_it_names() {
    run_test(async {
        static TURN: common::SiteLock = common::SiteLock::new(
            "lens_config_test:a_search_result_lens_draws_the_fields_it_names",
        );
        TURN.hold().await;
        let app = shared_app().await;
        let fields = vec![
            FieldDefinition::new("field_venue", FieldType::Text { max_length: None })
                .label("Venue"),
        ];
        put_chain_type(app, SEARCH_TYPE, fields.clone()).await;
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ =
                trovato_kernel::display::store::delete(&pool, SEARCH_TYPE, "search_result").await;
        });
        let _ = trovato_kernel::display::store::delete(&app.db, SEARCH_TYPE, "search_result").await;
        read_stored_lenses(app).await;
        let token = format!("zqlens{}", &Uuid::now_v7().simple().to_string()[20..]);
        let item = put_chain_item(
            app,
            SEARCH_TYPE,
            Uuid::nil(),
            serde_json::json!({ "field_venue": "Quayside boathouse" }),
        )
        .await;
        sqlx::query("UPDATE item SET title = $2 WHERE id = $1")
            .bind(item.id)
            .bind(format!("Harbour {token}"))
            .execute(&app.db)
            .await
            .unwrap();

        let search = |app: &'static TestApp, token: String| async move {
            let response = app
                .request(
                    Request::get(format!("/search?q={token}"))
                        .header("x-forwarded-for", "10.78.0.5")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await;
            assert_eq!(response.status(), StatusCode::OK);
            let bytes = axum::body::to_bytes(response.into_body(), 4_000_000)
                .await
                .unwrap();
            String::from_utf8_lossy(&bytes).to_string()
        };

        let html = search(app, token.clone()).await;
        assert!(html.contains(&token), "the result: {html}");
        assert!(!html.contains("Quayside boathouse"), "{html}");

        let config: trovato_kernel::display::lens::LensConfig =
            serde_json::from_value(serde_json::json!({
                "fields": [
                    { "field": "title", "look": "title" },
                    { "field": "field_venue", "look": "text_plain" }
                ]
            }))
            .unwrap();
        let saved = trovato_kernel::display::store::save(
            &app.db,
            SEARCH_TYPE,
            "search_result",
            &config,
            &fields,
        )
        .await
        .expect("save the lens configuration");
        assert!(saved.is_ok(), "{saved:?}");

        let html = search(app, token.clone()).await;
        assert!(html.contains("Quayside boathouse"), "the venue: {html}");
    });
}
