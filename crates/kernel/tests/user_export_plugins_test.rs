#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The account export's second half (B382b): what plugins contribute through
//! `tap_user_export`, the consent record, and the shape of the document.
//!
//! Needs the fixture and stock plugins built for wasm (`scripts/ci-build-plugins.sh`),
//! Postgres and Redis.

mod common;

use common::{TestApp, run_test};
use serde_json::{Value, json};
use tokio_stream::StreamExt;
use trovato_kernel::services::data_export::ArchiveWorker;
use uuid::Uuid;

const GOOD: &str = "test_user_export";
const BAD: &str = "test_user_export_bad";
const STOCK: [&str; 3] = [
    "trovato_audit_log",
    "trovato_content_locking",
    "trovato_record_ref",
];

fn plugins() -> Vec<&'static str> {
    [GOOD, BAD].into_iter().chain(STOCK).collect()
}

async fn app() -> TestApp {
    trovato_test_utils::env::load_dotenv();
    common::ensure_database_migrated(&trovato_test_utils::env::database_url()).await;
    let pool = sqlx::PgPool::connect(&trovato_test_utils::env::database_url())
        .await
        .unwrap();
    for plugin in plugins() {
        trovato_kernel::plugin::status::install_plugin(&pool, plugin, "1.0.0")
            .await
            .unwrap_or_else(|e| panic!("failed to install '{plugin}': {e:#}"));
    }
    pool.close().await;
    let app = TestApp::with_config(|config| {
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
    })
    .await;
    for plugin in STOCK {
        common::ensure_plugin_tables(&app, plugin);
    }
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        // Put the plugins' status back so they do not load in other test binaries.
        sqlx::query("UPDATE plugin_status SET status = 0 WHERE name = ANY($1)")
            .bind(plugins().into_iter().map(String::from).collect::<Vec<_>>())
            .execute(&pool)
            .await
            .unwrap();
    });
    app
}

async fn user(app: &TestApp, label: &str) -> Uuid {
    let name = format!("{label}_{}", Uuid::now_v7().simple());
    app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
        .await;
    let id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name=$1")
        .bind(&name)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        for query in [
            "DELETE FROM data_export_job WHERE user_id=$1",
            "DELETE FROM audit_log WHERE user_id=$1",
            "DELETE FROM editing_lock WHERE user_id=$1",
            "DELETE FROM record_event WHERE author_id=$1",
            "DELETE FROM comment WHERE author_id=$1",
            "DELETE FROM item WHERE author_id=$1",
            "DELETE FROM users WHERE id=$1",
        ] {
            sqlx::query(query).bind(id).execute(&pool).await.unwrap();
        }
    });
    id
}

/// Give `owner` rows in each stock plugin's table.
async fn seed_plugin_rows(app: &TestApp, owner: Uuid, label: &str) {
    sqlx::query("INSERT INTO audit_log (action, entity_type, entity_id, user_id) VALUES ('probe', 'item', $2, $1)")
        .bind(owner)
        .bind(label)
        .execute(&app.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO editing_lock (entity_type, entity_id, user_id, expires_at) VALUES ('item', $2, $1, 4102444800)")
        .bind(owner)
        .bind(format!("{label}-{}", Uuid::now_v7()))
        .execute(&app.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO record_event (id, title, author_id, created, changed) VALUES ($1, $2, $3, 1, 1)")
        .bind(Uuid::now_v7())
        .bind(label)
        .bind(owner)
        .execute(&app.db)
        .await
        .unwrap();
}

async fn export_of(app: &TestApp, owner: Uuid) -> Value {
    let storage = app.state.files().storage().clone();
    let worker = ArchiveWorker {
        pool: app.db.clone(),
        storage: storage.clone(),
        sessions: app.state.session_registry().clone(),
        mail: None,
        site_url: "http://example.test".into(),
        domains: app.state.tenant_domains().clone(),
        part_max: 64 * 1024 * 1024,
        retention_hours: 1,
        dispatcher: app.state.tap_dispatcher().clone(),
        tap_services: app.state.tap_services().clone(),
    };
    let job = Uuid::now_v7();
    sqlx::query("INSERT INTO data_export_job(id,user_id) VALUES($1,$2)")
        .bind(job)
        .bind(owner)
        .execute(&app.db)
        .await
        .unwrap();
    let pool = app.db.clone();
    let store = storage.clone();
    common::defer_cleanup(move || async move {
        let parts: Option<Value> =
            sqlx::query_scalar("SELECT parts FROM data_export_job WHERE id=$1")
                .bind(job)
                .fetch_optional(&pool)
                .await
                .unwrap();
        for part in parts.iter().flat_map(|p| p.as_array().unwrap()) {
            let uri = part["uri"].as_str().unwrap();
            if store.exists(uri).await.unwrap() {
                store.delete(uri).await.unwrap();
            }
        }
    });
    worker.run().await.unwrap();
    let (status, parts): (String, Value) =
        sqlx::query_as("SELECT status, parts FROM data_export_job WHERE id=$1")
            .bind(job)
            .fetch_one(&app.db)
            .await
            .unwrap();
    assert_eq!(status, "ready", "the export must succeed");
    let mut joined = Vec::new();
    for part in parts.as_array().unwrap() {
        let mut file = storage
            .read_stream(part["uri"].as_str().unwrap(), None)
            .await
            .unwrap();
        while let Some(chunk) = file.stream.next().await {
            joined.extend_from_slice(&chunk.unwrap());
        }
    }
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(joined)).unwrap();
    serde_json::from_reader(archive.by_name("export.json").unwrap()).unwrap()
}

fn rows_of(export: &Value, plugin: &str) -> Vec<Value> {
    export["plugins"][plugin]
        .as_array()
        .unwrap_or_else(|| panic!("{plugin} must contribute"))
        .iter()
        .flat_map(|set| set["records"].as_array().unwrap().clone())
        .collect()
}

#[test]
fn plugins_contribute_only_the_asking_accounts_rows() {
    run_test(async {
        let app = app().await;
        let me = user(&app, "expme").await;
        let other = user(&app, "expother").await;
        seed_plugin_rows(&app, me, "mine").await;
        seed_plugin_rows(&app, other, "theirs").await;

        let export = export_of(&app, me).await;

        // A fixture returning two records lands under its own name, and a
        // claim to be another plugin does not move or overwrite anything.
        assert_eq!(export["plugins"][GOOD][0]["data_type"], "probe");
        assert_eq!(rows_of(&export, GOOD).len(), 2);
        assert!(
            rows_of(&export, GOOD)
                .iter()
                .all(|r| r["user_id"] == me.to_string())
        );
        assert!(
            !rows_of(&export, "trovato_audit_log")
                .iter()
                .any(|r| r.get("n").is_some()),
            "one plugin must not write into another's key"
        );

        // A plugin answering with something that is not a list is named, and
        // the export still succeeded (`export_of` asserts the job is ready).
        let errors = export["plugin_errors"].as_array().unwrap();
        assert!(
            errors
                .iter()
                .any(|e| e["plugin"] == BAD && e["error"].is_string())
        );
        assert!(export["plugins"].get(BAD).is_none());

        let audit = rows_of(&export, "trovato_audit_log");
        let events = rows_of(&export, "trovato_record_ref");
        assert!(
            audit.iter().all(|r| r["user_id"] == me.to_string()),
            "audit_log: only the asking account's rows"
        );
        assert_eq!(audit.iter().filter(|r| r["entity_id"] == "mine").count(), 1);
        assert_eq!(events.len(), 1, "record_ref: only the asking account's row");
        assert_eq!(events[0]["title"], "mine");
        let locks = rows_of(&export, "trovato_content_locking");
        assert_eq!(locks.len(), 1);
        assert!(locks[0]["entity_id"].as_str().unwrap().starts_with("mine-"));
        assert!(
            !export.to_string().contains(&other.to_string()),
            "another account's id must appear nowhere in the export"
        );
    });
}

#[test]
fn consent_is_exported_with_nulls_and_with_values() {
    run_test(async {
        let app = app().await;
        let id = user(&app, "expconsent").await;
        sqlx::query("UPDATE users SET consent_given=NULL, consent_date=NULL, consent_version=NULL, data_retention_days=NULL WHERE id=$1")
            .bind(id)
            .execute(&app.db)
            .await
            .unwrap();
        let export = export_of(&app, id).await;
        let consent = export["consent"].as_object().expect("consent is present");
        for key in ["given", "date", "policy_version", "data_retention_days"] {
            assert!(consent.contains_key(key), "{key} must be present");
            assert!(consent[key].is_null(), "{key} must be null");
        }

        sqlx::query("UPDATE users SET consent_given=TRUE, consent_date='2026-01-02T03:04:05Z', consent_version='2026-01', data_retention_days=365 WHERE id=$1")
            .bind(id)
            .execute(&app.db)
            .await
            .unwrap();
        let export = export_of(&app, id).await;
        assert_eq!(
            export["consent"],
            json!({"given": true, "date": "2026-01-02T03:04:05Z", "policy_version": "2026-01", "data_retention_days": 365})
        );
    });
}

#[test]
fn the_export_is_valid_against_its_schema_and_as2() {
    run_test(async {
        let app = app().await;
        let id = user(&app, "expas2").await;
        app.ensure_conference_type().await;
        let item = Uuid::now_v7();
        let comment = Uuid::now_v7();
        let reply = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, sticky, fields, language) \
             VALUES ($1, 'conference', 'A title', $2, 1, 1700000000, 1700000100, 0, 0, $3, 'en')",
        )
        .bind(item)
        .bind(id)
        .bind(json!({"body": {"value": "<p>Hello</p>", "format": "filtered_html"}}))
        .execute(&app.db)
        .await
        .unwrap();
        for (cid, parent) in [(comment, None), (reply, Some(comment))] {
            sqlx::query(
                "INSERT INTO comment (id, item_id, parent_id, author_id, body, body_format, status, created, changed) \
                 VALUES ($1, $2, $3, $4, 'Remark', 'plain_text', 1, 1700000200, 1700000200)",
            )
            .bind(cid)
            .bind(item)
            .bind(parent)
            .bind(id)
            .execute(&app.db)
            .await
            .unwrap();
        }
        let export = export_of(&app, id).await;

        let schema: Value = serde_json::from_str(
            &std::fs::read_to_string(
                common::project_root().join("docs/schemas/trovato-data-export-2.json"),
            )
            .unwrap(),
        )
        .unwrap();
        let validator = jsonschema::validator_for(&schema).unwrap();
        let problems: Vec<String> = validator
            .iter_errors(&export)
            .map(|e| format!("{e} at {}", e.instance_path()))
            .collect();
        assert!(
            problems.is_empty(),
            "export must match the schema: {problems:?}"
        );

        assert_eq!(
            export["@context"][0],
            "https://www.w3.org/ns/activitystreams"
        );
        let base = "http://example.test";
        let profile = format!("{base}/user/{id}");
        let article = &export["items"][0];
        assert_eq!(article["type"], "Article");
        assert_eq!(article["id"], format!("{base}/item/{item}"));
        assert_eq!(article["attributedTo"], profile);
        assert_eq!(article["published"], "2023-11-14T22:13:20Z");
        assert_eq!(article["name"], "A title");
        assert!(article["content"].as_str().unwrap().contains("Hello"));
        assert_eq!(export["account"]["url"], profile);

        let comments = export["comments"].as_array().unwrap();
        let note = |cid: Uuid| {
            comments
                .iter()
                .find(|c| c["trovato:id"] == cid.to_string())
                .unwrap()
        };
        assert_eq!(note(comment)["type"], "Note");
        assert_eq!(note(comment)["inReplyTo"], article["id"]);
        assert_eq!(note(reply)["inReplyTo"], note(comment)["id"]);
        assert_eq!(note(comment)["attributedTo"], profile);
        assert!(note(comment)["published"].is_string());
    });
}
