#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A plugin-declared content type keeps its fields across a database round trip.
//!
//! Two shapes were written to `item_type.settings`. The core seed migration and
//! every admin-side writer stored `{"fields": [...]}`; plugin registration
//! stored the bare array `[...]`. The reader only ever understood the object
//! shape and returned an empty `Vec` for anything else, without a word.
//!
//! So `page`, seeded by the migration, rendered its body field, while `blog`
//! and every other plugin-declared type rendered a title and a Published
//! checkbox and nothing else. The same empty list reached
//! `validate_required_fields`, so an item with a required field left empty
//! saved cleanly.
//!
//! These drive the **real** writer (`sync_from_plugins`, against the real
//! `trovato_blog` wasm), the **real** reader (`reload_from_db`), and the real
//! admin routes over HTTP.
//!
//! Build the wasm first:
//!
//! ```text
//! cargo build -p trovato_blog --target wasm32-wasip1 --release \
//!   && cp target/wasm32-wasip1/release/trovato_blog.wasm plugins/trovato_blog/
//! ```

mod common;

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app};

use trovato_kernel::content::ContentTypeRegistry;
use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
use trovato_kernel::tap::{TapDispatcher, TapRegistry};

/// The plugin under test declares `blog` with a required `field_body` and a
/// multi-valued `field_tags`.
const PLUGIN: &str = "trovato_blog";
const TYPE: &str = "blog";

/// Serializes the runs of the normalization migration this file makes, so two
/// copies of the test never run its two statements over each other's rows.
const MIGRATION_RUN_LOCK: i64 = 0x_F405_0000_0343;

static DISPATCHER: OnceLock<Arc<TapDispatcher>> = OnceLock::new();

/// Every test here but the legacy-row one reads or rewrites the one shared
/// `blog` type, and three of them change its settings and put them back. Run
/// together they read each other's half-made changes, and a restore taken from
/// a snapshot of another test's edit puts that edit back. So the tests that
/// touch `blog` take turns, holding the turn through their cleanups, in every
/// process on the database.
static SITE: common::SiteLock = common::SiteLock::new("type:blog");

fn plugins_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("plugins")
}

fn dispatcher() -> Arc<TapDispatcher> {
    DISPATCHER
        .get_or_init(|| {
            let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("create runtime");
            runtime
                .load_plugin(&plugins_dir().join(PLUGIN))
                .unwrap_or_else(|e| {
                    panic!(
                        "failed to load '{PLUGIN}': {e:#}\n\
                         build it: cargo build -p {PLUGIN} --target wasm32-wasip1 --release \
                         && cp target/wasm32-wasip1/release/{PLUGIN}.wasm plugins/{PLUGIN}/"
                    )
                });
            let runtime = Arc::new(runtime);
            let registry = Arc::new(TapRegistry::from_plugins(&runtime));
            Arc::new(TapDispatcher::new(runtime, registry))
        })
        .clone()
}

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

/// Register `blog` exactly as startup does, through the real writer.
async fn register_through_the_real_writer(app: &TestApp) {
    ContentTypeRegistry::new(app.db.clone(), Duration::from_secs(60), Default::default())
        .sync_from_plugins(&dispatcher())
        .await
        .expect("sync content types from plugins");
}

/// Pull a hidden input's value out of rendered form HTML.
fn input_value(html: &str, name: &str) -> Option<String> {
    let needle = format!(r#"name="{name}""#);
    let at = html.find(&needle)?;
    let start = html[..at].rfind('<')?;
    let end = at + html[at..].find('>')?;
    let tag = &html[start..end];
    let vat = tag.find(r#"value=""#)? + 7;
    let vend = tag[vat..].find('"')? + vat;
    Some(tag[vat..vend].to_string())
}

/// **The finding, at the writer.** Plugin registration stores the canonical
/// object shape, so the reader gets the fields back.
#[test]
fn plugin_registration_writes_the_canonical_settings_shape() {
    run_test(async {
        let app = shared_app().await;
        SITE.hold().await;
        register_through_the_real_writer(app).await;

        let settings: serde_json::Value =
            sqlx::query_scalar("SELECT settings FROM item_type WHERE type = $1")
                .bind(TYPE)
                .fetch_one(&app.db)
                .await
                .expect("the sync must have written a 'blog' row");

        assert!(
            settings.is_object(),
            "item_type.settings must be the canonical object shape, got {}: {settings}",
            if settings.is_array() {
                "the bare array the reader cannot read"
            } else {
                "neither an object nor an array"
            }
        );
        let fields = settings
            .get("fields")
            .and_then(|v| v.as_array())
            .expect("the object must carry a 'fields' array");
        // The type may carry fields another plugin or an earlier target added to the
        // shared `blog` row (the block editor adds `field_content`); the two the
        // blog plugin declares are what this reads.
        let names: Vec<&str> = fields
            .iter()
            .filter_map(|f| f.get("field_name").and_then(|n| n.as_str()))
            .collect();
        assert!(
            names.contains(&"field_body") && names.contains(&"field_tags"),
            "site declares field_body and field_tags: {names:?}"
        );
    });
}

/// **The finding, at the reader.** Loading from the database keeps the fields
/// instead of silently flattening them to none.
#[test]
fn a_database_round_trip_keeps_the_declared_fields() {
    run_test(async {
        let app = shared_app().await;
        SITE.hold().await;
        register_through_the_real_writer(app).await;

        // Drop anything the cache is holding, so this reads the database.
        app.state.content_types().invalidate(TYPE);
        app.state
            .content_types()
            .reload_from_db()
            .await
            .expect("reload content types from the database");

        let def = app
            .state
            .content_types()
            .get(TYPE)
            .expect("'blog' must be in the registry");
        let names: Vec<&str> = def.fields.iter().map(|f| f.field_name.as_str()).collect();
        assert!(
            names.contains(&"field_body") && names.contains(&"field_tags"),
            "a round trip through the database dropped site's fields: {names:?}"
        );
        assert!(
            def.fields
                .iter()
                .any(|f| f.field_name == "field_body" && f.required),
            "field_body must come back still marked required"
        );
    });
}

/// **The visible symptom.** The admin add form renders the type's declared
/// field inputs, not just a title and a Published checkbox.
#[test]
fn the_admin_add_form_renders_the_declared_fields() {
    run_test(async {
        let app = shared_app().await;
        SITE.hold().await;
        register_through_the_real_writer(app).await;
        app.state.content_types().invalidate(TYPE);
        app.state
            .content_types()
            .reload_from_db()
            .await
            .expect("reload content types");
        app.ensure_plugin_enabled(PLUGIN).await;

        let cookies = common::owned_login(app, "ctshapeform", true).await.1;

        let page = app
            .request_with_cookies(
                Request::builder()
                    .uri(format!("/admin/content/add/{TYPE}"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(page.status(), StatusCode::OK);
        let html = body_string(page).await;

        assert!(
            html.contains(r#"name="field_body""#),
            "the add form rendered none of site's declared fields"
        );
        // An unlimited field is posted as `field_tags[0]`, `field_tags[1]`, …
        // and the form renders one empty slot for a new item.
        assert!(
            html.contains(r#"name="field_tags[0]""#),
            "the add form is missing field_tags"
        );
    });
}

/// **The other half of the same defect.** An empty field list disabled
/// validation, so a required field could be left empty. It cannot now.
#[test]
fn a_save_missing_a_required_field_is_refused() {
    run_test(async {
        let app = shared_app().await;
        SITE.hold().await;
        register_through_the_real_writer(app).await;
        app.state.content_types().invalidate(TYPE);
        app.state
            .content_types()
            .reload_from_db()
            .await
            .expect("reload content types");
        app.ensure_plugin_enabled(PLUGIN).await;

        let cookies = common::owned_login(app, "ctshapereq", true).await.1;

        // This binary shares a database with every other test target, and with
        // its own earlier runs. Clear the row this case asserts the absence of.
        sqlx::query("DELETE FROM item WHERE title = 'A blog post with no body'")
            .execute(&app.db)
            .await
            .unwrap();

        // Render the form to get a CSRF token a browser would carry.
        let page = app
            .request_with_cookies(
                Request::builder()
                    .uri(format!("/admin/content/add/{TYPE}"))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(page.status(), StatusCode::OK);
        let html = body_string(page).await;
        let csrf = input_value(&html, "_token").expect("the form must carry a CSRF token");
        let build_id =
            input_value(&html, "_form_build_id").expect("the form must carry a build id");

        // Post a title and no field_body, which is required. The title is
        // spelled with `+` for its spaces, as a browser would send it.
        let form_body = format!(
            "_token={csrf}&_form_build_id={build_id}&title=A+site+post+with+no+body&status=1"
        );
        let response = app
            .request_with_cookies(
                Request::builder()
                    .method("POST")
                    .uri(format!("/admin/content/add/{TYPE}"))
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(form_body))
                    .unwrap(),
                &cookies,
            )
            .await;

        let status = response.status();
        let body = body_string(response).await;
        assert!(
            body.contains("Body is required"),
            "a required field left empty must be refused; got {status} and a page that did not \
             mention it"
        );

        let saved: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM item WHERE title = 'A blog post with no body'",
        )
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(saved, 0, "the refused item must not have been written");
    });
}

/// The shipped migration repairs a row already written in the old shape.
///
/// This runs the migration's own SQL text, read from the file, against a
/// seeded legacy row — so it tests what ships rather than a copy of it. The
/// row has a name no other test uses, and is cleaned up either side, so it
/// does not depend on what else has touched this shared database.
#[test]
fn the_migration_repairs_a_legacy_array_shaped_row() {
    run_test(async {
        let app = shared_app().await;
        // A name of this run's own: the other copy seeds and deletes its row too.
        let scratch = format!(
            "ct_legacy_{}",
            &uuid::Uuid::now_v7().simple().to_string()[20..]
        );
        let scratch_name = scratch.as_str();

        let migration = std::fs::read_to_string(
            common::project_root()
                .join("crates/kernel/migrations/20260925000001_normalize_item_type_settings.sql"),
        )
        .expect("read the normalization migration");

        let legacy = serde_json::json!([{
            "field_name": "field_legacy",
            "field_type": "TextLong",
            "label": "Legacy",
            "required": true,
            "cardinality": 1,
            "settings": {},
            "personal_data": false,
        }]);

        // Seed, migrate and read in one transaction, under a lock the other
        // copy of this test takes too. The migration is two statements over
        // every row: run at the same time, one copy's first `UPDATE` began
        // before the other's seeded row committed and so missed it, and its
        // second `UPDATE` then saw the committed array and blanked it to `{}`.
        // Inside a transaction the seeded row is this copy's alone until
        // the migration has lifted it.
        let mut tx = app.db.begin().await.expect("begin the migration run");
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(MIGRATION_RUN_LOCK)
            .execute(&mut *tx)
            .await
            .expect("take the migration run lock");

        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
             VALUES ($1, 'Legacy Shape', '', true, 'Title', 'test', $2) \
             ON CONFLICT (type) DO UPDATE SET settings = EXCLUDED.settings",
        )
        .bind(scratch_name)
        .bind(&legacy)
        .execute(&mut *tx)
        .await
        .expect("seed a row in the legacy array shape");

        sqlx::raw_sql(sqlx::AssertSqlSafe(migration))
            .execute(&mut *tx)
            .await
            .expect("apply the normalization migration");

        let settings: serde_json::Value =
            sqlx::query_scalar("SELECT settings FROM item_type WHERE type = $1")
                .bind(scratch_name)
                .fetch_one(&mut *tx)
                .await
                .unwrap();

        sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(scratch_name)
            .execute(&mut *tx)
            .await
            .unwrap();
        tx.commit().await.expect("commit the migration run");

        assert_eq!(
            settings,
            serde_json::json!({ "fields": legacy }),
            "the migration must lift a bare array into the canonical object shape"
        );

        // And the field definitions survive the lift intact.
        let fields: Vec<trovato_sdk::types::FieldDefinition> =
            serde_json::from_value(settings.get("fields").unwrap().clone())
                .expect("the migrated fields must still deserialize");
        assert_eq!(fields.len(), 1);
        assert_eq!(fields[0].field_name, "field_legacy");
        assert!(fields[0].required);
    });
}

/// Read `blog`'s `settings` column as the database stores it, both as text (for
/// byte comparison between boots) and as a value.
async fn site_settings(app: &TestApp) -> (String, serde_json::Value) {
    let text: String = sqlx::query_scalar("SELECT settings::text FROM item_type WHERE type = $1")
        .bind(TYPE)
        .fetch_one(&app.db)
        .await
        .expect("read site's settings");
    let value = serde_json::from_str(&text).expect("settings is JSON");
    (text, value)
}

/// The field names in a settings object, in stored order.
fn field_names(settings: &serde_json::Value) -> Vec<String> {
    settings
        .get("fields")
        .and_then(|v| v.as_array())
        .expect("settings must carry a 'fields' array")
        .iter()
        .map(|f| f["field_name"].as_str().unwrap_or_default().to_string())
        .collect()
}

/// `blog` as a fresh registry reads it from the database.
async fn site_from_a_fresh_registry(app: &TestApp) -> trovato_sdk::types::ContentTypeDefinition {
    let registry =
        ContentTypeRegistry::new(app.db.clone(), Duration::from_secs(60), Default::default());
    registry
        .reload_from_db()
        .await
        .expect("reload content types from the database");
    registry.get(TYPE).expect("'blog' must be in the registry")
}

/// Plugin registration runs on every boot. It used to write the declared field
/// list over the whole `settings` column, so every boot dropped the settings
/// keys an admin saved and every field an admin added to a plugin type.
#[test]
fn plugin_registration_keeps_admin_settings_and_fields_across_boots() {
    run_test(async {
        let app = shared_app().await;
        SITE.hold().await;
        app.restore_content_type_on_exit(TYPE).await;

        // Boot once.
        register_through_the_real_writer(app).await;

        // Change the type through the real admin paths.
        let registry = app.state.content_types();
        registry.invalidate(TYPE);
        let def = registry
            .get_or_load(TYPE)
            .await
            .expect("load site")
            .expect("site exists after registration");
        registry
            .update(
                TYPE,
                &def.label,
                Some(&def.description),
                serde_json::json!({
                    "published_default": false,
                    "revision_default": true,
                    "probe_key": "b34-probe",
                }),
            )
            .await
            .expect("update site through the admin path");
        registry
            .add_field(TYPE, "field_admin_note", "Admin note", "text")
            .await
            .expect("add an admin field to site");

        let mut previous: Option<String> = None;
        for boot in 2..=3 {
            register_through_the_real_writer(app).await;

            let (text, settings) = site_settings(app).await;
            assert_eq!(
                settings.get("probe_key"),
                Some(&serde_json::json!("b34-probe")),
                "boot {boot} dropped the admin settings key 'probe_key': {text}"
            );
            assert_eq!(
                settings.get("published_default"),
                Some(&serde_json::json!(false)),
                "boot {boot} dropped 'published_default': {text}"
            );
            assert_eq!(
                settings.get("revision_default"),
                Some(&serde_json::json!(true)),
                "boot {boot} dropped 'revision_default': {text}"
            );
            let names = field_names(&settings);
            for name in ["field_body", "field_tags", "field_admin_note"] {
                assert!(
                    names.iter().any(|n| n == name),
                    "boot {boot} left site without {name} in settings: {names:?}"
                );
            }

            let def = site_from_a_fresh_registry(app).await;
            let cached: Vec<&str> = def.fields.iter().map(|f| f.field_name.as_str()).collect();
            for name in ["field_body", "field_tags", "field_admin_note"] {
                assert!(
                    cached.contains(&name),
                    "boot {boot}: a fresh registry reads site without {name}: {cached:?}"
                );
            }

            if let Some(previous) = &previous {
                assert_eq!(
                    previous, &text,
                    "registering the same declaration again must not change settings"
                );
            }
            previous = Some(text);
        }
    });
}

/// An administrator's edit of a field a plugin declares survives the next
/// boot: the declaration is merged setting by setting against the plugin's
/// last one (`content::declared`), so the label and `required` the admin set
/// stay, every setting nobody changed is the plugin's, and the field order is
/// kept. Before that merge (B34 to BG11p3) the plugin's definition replaced
/// the admin's edit at every boot.
#[test]
fn plugin_registration_keeps_an_admin_edit_of_its_own_field() {
    run_test(async {
        let app = shared_app().await;
        SITE.hold().await;
        app.restore_content_type_on_exit(TYPE).await;

        register_through_the_real_writer(app).await;
        let (_, declared) = site_settings(app).await;
        let declared_order = field_names(&declared);
        let declared_body = declared["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["field_name"] == "field_body")
            .expect("site declares field_body")
            .clone();
        assert_eq!(declared_body["required"], serde_json::json!(true));

        let registry = app.state.content_types();
        registry.invalidate(TYPE);
        registry
            .update_field(TYPE, "field_body", "Edited by an admin", false, 1)
            .await
            .expect("edit field_body through the admin path");

        register_through_the_real_writer(app).await;

        let (text, settings) = site_settings(app).await;
        let body = settings["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["field_name"] == "field_body")
            .cloned()
            .expect("field_body stays");
        assert_eq!(body["label"], "Edited by an admin", "{text}");
        assert_eq!(body["required"], false, "{text}");
        let mut rest = body.clone();
        let mut declared_rest = declared_body.clone();
        for field in [&mut rest, &mut declared_rest] {
            let object = field.as_object_mut().unwrap();
            object.remove("label");
            object.remove("required");
        }
        assert_eq!(
            rest, declared_rest,
            "every setting the admin did not change is the plugin's: {text}"
        );
        assert_eq!(
            field_names(&settings),
            declared_order,
            "registration must keep the field order"
        );
    });
}

/// `trovato_blog` declares no title label, so the label an admin set on `blog`
/// is the row's to keep; registration used to reset it to "Title".
#[test]
fn plugin_registration_keeps_an_admin_title_label() {
    run_test(async {
        let app = shared_app().await;
        SITE.hold().await;
        app.restore_content_type_on_exit(TYPE).await;

        register_through_the_real_writer(app).await;

        let registry = app.state.content_types();
        registry.invalidate(TYPE);
        let def = registry
            .get_or_load(TYPE)
            .await
            .expect("load site")
            .expect("site exists after registration");
        registry
            .update(
                TYPE,
                &def.label,
                Some(&def.description),
                serde_json::json!({ "title_label": "Headline" }),
            )
            .await
            .expect("set a title label through the admin path");

        register_through_the_real_writer(app).await;

        let column: Option<String> =
            sqlx::query_scalar("SELECT title_label FROM item_type WHERE type = $1")
                .bind(TYPE)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(
            column.as_deref(),
            Some("Headline"),
            "registration reset the admin's title label"
        );
        assert_eq!(
            site_from_a_fresh_registry(app).await.title_label.as_deref(),
            Some("Headline"),
            "a fresh registry must read the admin's title label"
        );
    });
}
