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
const STOCK: [&str; 4] = [
    "trovato_audit_log",
    "trovato_content_locking",
    "trovato_record_ref",
    "trovato_oidc_login",
];

fn plugins() -> Vec<&'static str> {
    [GOOD, BAD].into_iter().chain(STOCK).collect()
}

/// The plugin status rows are site wide: one test restoring them while another
/// exports would disable a plugin under it, in this process or in the other
/// copy of this binary on the same database (the flake gate's second lane,
/// which a process-local mutex never saw: its restore removed the fixture's
/// row and the export came back without it). Each test holds this until its
/// cleanups ran.
static PLUGIN_STATE: common::SiteLock = common::SiteLock::new("plugin:test_user_export");

/// `trovato_record_ref`'s status row is also switched on and off by the
/// record targets (`admin_record_view_test`, `record_gather_projection_test`,
/// `record_gather_fixture_test`) under this name, and CI's shard bundle runs
/// targets side by side on one database: held from this test's install to its
/// restore, so neither side changes the row under the other.
static RECORD_REF_STATUS: common::SiteLock = common::SiteLock::new("plugin:trovato_record_ref");

/// The app of every test here, started with the plugins enabled. One start: each
/// compiles all six. It keeps them whatever the status rows say between two tests,
/// which each put back.
static APP: tokio::sync::OnceCell<TestApp> = tokio::sync::OnceCell::const_new();

async fn app() -> &'static TestApp {
    PLUGIN_STATE.hold().await;
    RECORD_REF_STATUS.hold().await;
    trovato_test_utils::env::load_dotenv();
    common::ensure_database_migrated(&trovato_test_utils::env::database_url()).await;
    let pool = sqlx::PgPool::connect(&trovato_test_utils::env::database_url())
        .await
        .unwrap();
    // Remember each plugin's status row, to put back exactly what was there.
    let before: Vec<(String, i16, String)> =
        sqlx::query_as("SELECT name, status, version FROM plugin_status WHERE name = ANY($1)")
            .bind(plugins().into_iter().map(String::from).collect::<Vec<_>>())
            .fetch_all(&pool)
            .await
            .unwrap();
    let restore_pool = pool.clone();
    common::defer_cleanup(move || async move {
        for name in plugins() {
            match before.iter().find(|(n, _, _)| n == name) {
                Some((_, status, version)) => sqlx::query(
                    "UPDATE plugin_status SET status = $2, version = $3 WHERE name = $1",
                )
                .bind(name)
                .bind(status)
                .bind(version)
                .execute(&restore_pool)
                .await
                .unwrap(),
                None => sqlx::query("DELETE FROM plugin_status WHERE name = $1")
                    .bind(name)
                    .execute(&restore_pool)
                    .await
                    .unwrap(),
            };
        }
    });
    for plugin in plugins() {
        trovato_kernel::plugin::status::install_plugin(&pool, plugin, "1.0.0")
            .await
            .unwrap_or_else(|e| panic!("failed to install '{plugin}': {e:#}"));
    }
    APP.get_or_init(|| async {
        let app = TestApp::with_config(|config| {
            if std::env::var_os("PLUGINS_DIR").is_none() {
                config.plugins_dirs = vec![common::project_root().join("plugins")];
            }
        })
        .await;
        for plugin in STOCK {
            common::ensure_plugin_tables(&app, plugin);
        }
        app
    })
    .await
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
            common::comments::REMOVE_BY,
            "DELETE FROM item WHERE author_id=$1",
            "DELETE FROM file_managed WHERE owner_id=$1",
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
    sqlx::query("INSERT INTO record_event (id, title, author_id, secret_notes, created, changed) VALUES ($1, $2, $3, 'hush-secret', 1, 1)")
        .bind(Uuid::now_v7())
        .bind(label)
        .bind(owner)
        .execute(&app.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO external_identity (tenant_id, provider, issuer, subject, user_id, refresh_ciphertext) VALUES ($1, 'probe', 'https://idp.example', $2, $3, '\\xdeadbeef')")
        .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
        .bind(format!("{label}-{}", Uuid::now_v7()))
        .bind(owner)
        .execute(&app.db)
        .await
        .unwrap();
}

async fn export_of(app: &TestApp, owner: Uuid) -> Value {
    export_with_names(app, owner).await.0
}

/// The export document and the name of every entry in the archive.
async fn export_with_names(app: &TestApp, owner: Uuid) -> (Value, Vec<String>) {
    export_on(app, owner, None).await
}

/// [`export_with_names`] asked for on the site `tenant`'s own host.
async fn export_on(app: &TestApp, owner: Uuid, tenant: Option<Uuid>) -> (Value, Vec<String>) {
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
        permissions: app.state.permissions().clone(),
    };
    let job = Uuid::now_v7();
    sqlx::query("INSERT INTO data_export_job(id,user_id,tenant_id) VALUES($1,$2,$3)")
        .bind(job)
        .bind(owner)
        .bind(tenant)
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
    let names: Vec<String> = archive
        .file_names()
        .map(|name| name.unwrap().to_string())
        .collect();
    let document = serde_json::from_reader(archive.by_name("export.json").unwrap()).unwrap();
    (document, names)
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
        let me = user(app, "expme").await;
        let other = user(app, "expother").await;
        seed_plugin_rows(app, me, "mine").await;
        seed_plugin_rows(app, other, "theirs").await;

        let export = export_of(app, me).await;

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
        let identities = rows_of(&export, "trovato_oidc_login");
        assert_eq!(identities.len(), 1, "oidc: only the asking account's link");
        assert_eq!(identities[0]["provider"], "probe");
        assert!(
            identities[0].get("refresh_ciphertext").is_none(),
            "the stored refresh token is credential material"
        );
        assert!(
            !export.to_string().contains("hush-secret"),
            "a field that needs a permission the archive does not hold is left out"
        );
        assert!(
            !export.to_string().contains(&other.to_string()),
            "another account's id must appear nowhere in the export"
        );
    });
}

/// A network administrator's archive has the rows they left on sites, which name
/// nobody there; one made on a site's own host has not.
#[test]
fn a_network_administrators_export_has_their_rows_on_sites() {
    run_test(async {
        let app = app().await;
        let me = user(app, "expboss").await;
        let machine = format!("exp-{}", Uuid::now_v7().simple());
        let site = trovato_kernel::models::tenant::Tenant::create(&app.db, &machine, &machine)
            .await
            .unwrap()
            .id;
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM tenant WHERE id = $1")
                .bind(site)
                .execute(&pool)
                .await
                .unwrap();
        });
        let actor = trovato_kernel::services::audit::AuditActor {
            user_id: Some(me),
            ip: "203.0.113.88".to_string(),
            user_agent: String::new(),
        };
        let audit = trovato_kernel::services::audit::AuditService::new(app.db.clone());
        let me_there = me.to_string();
        trovato_kernel::tenant_scope::scope(
            trovato_kernel::tenant_scope::Scope {
                tenant: site,
                network_host: false,
            },
            actor.scope(audit.log(
                site,
                "update",
                "probe",
                &me_there,
                Some(me),
                "203.0.113.88",
                serde_json::json!({ "mail": "boss@example.test" }),
            )),
        )
        .await
        .unwrap();

        let of_probe = |export: &Value| -> Vec<Value> {
            rows_of(export, "trovato_audit_log")
                .into_iter()
                .filter(|r| r["entity_type"] == "probe")
                .collect()
        };
        // A single site's request names no site, the main site's names it.
        for asked_on in [
            None,
            Some(trovato_kernel::models::tenant::DEFAULT_TENANT_ID),
        ] {
            let rows = of_probe(&export_on(app, me, asked_on).await.0);
            assert_eq!(rows.len(), 1, "{rows:?}");
            assert_eq!(rows[0]["user_id"], me_there);
            assert_eq!(rows[0]["entity_id"], me_there);
            assert_eq!(rows[0]["ip_address"], "203.0.113.88");
            assert_eq!(rows[0]["details"]["mail"], "boss@example.test");
        }
        let on_the_site = export_on(app, me, Some(site)).await.0;
        assert_eq!(of_probe(&on_the_site), Vec::<Value>::new());
    });
}

#[test]
fn consent_is_exported_with_nulls_and_with_values() {
    run_test(async {
        let app = app().await;
        let id = user(app, "expconsent").await;
        sqlx::query("UPDATE users SET consent_given=NULL, consent_date=NULL, consent_version=NULL, data_retention_days=NULL WHERE id=$1")
            .bind(id)
            .execute(&app.db)
            .await
            .unwrap();
        let export = export_of(app, id).await;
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
        let export = export_of(app, id).await;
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
        let id = user(app, "expas2").await;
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
            common::comments::Seed {
                id: cid,
                parent,
                created: 1700000200,
                ..common::comments::Seed::new(item, id, "Remark")
            }
            .store(&app.db)
            .await;
        }
        let export = export_of(app, id).await;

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

#[test]
fn large_sets_are_complete_and_a_failed_read_is_named() {
    run_test(async {
        let app = app().await;
        let me = user(app, "explarge").await;
        // One more than a page, so a plugin that stops at its first page loses a row.
        sqlx::query("INSERT INTO audit_log (action, entity_type, entity_id, user_id) SELECT 'probe', 'item', 'n' || n, $1 FROM generate_series(1, 501) n")
            .bind(me)
            .execute(&app.db)
            .await
            .unwrap();
        // Lock ids of its own: the lock table's key is the entity alone, so the
        // other copy of this test, seeding at the same moment, must not share them.
        let lock_prefix = format!("{}-", common::owned_name("explarge"));
        sqlx::query("INSERT INTO editing_lock (entity_type, entity_id, user_id, expires_at) SELECT 'item', $2 || n, $1, 4102444800 FROM generate_series(1, 501) n")
            .bind(me)
            .bind(&lock_prefix)
            .execute(&app.db)
            .await
            .unwrap();
        sqlx::query("INSERT INTO record_event (id, title, author_id, created, changed) SELECT gen_random_uuid(), 'n' || n, $1, n, n FROM generate_series(1, 501) n")
            .bind(me)
            .execute(&app.db)
            .await
            .unwrap();
        let export = export_of(app, me).await;
        for (plugin, key) in [
            ("trovato_audit_log", "entity_id"),
            ("trovato_content_locking", "entity_id"),
            ("trovato_record_ref", "title"),
        ] {
            let rows = rows_of(&export, plugin);
            let distinct: std::collections::HashSet<_> =
                rows.iter().map(|r| r[key].to_string()).collect();
            assert_eq!(rows.len(), 501, "{plugin}: every row is exported");
            assert_eq!(distinct.len(), 501, "{plugin}: no row twice");
        }

        // A read that fails is a failure of that plugin's export, not an empty set.
        // With a row in each table: over none, a statement the server has prepared
        // before never looks at the account it is given, and does not fail.
        seed_plugin_rows(app, me, "failed").await;
        let services = app.state.tap_services().clone();
        for plugin in STOCK {
            let state = trovato_kernel::tap::RequestState::new(
                trovato_kernel::tap::UserContext::authenticated(me, Vec::new()),
                services.clone(),
            );
            let outcome = app
                .state
                .tap_dispatcher()
                .dispatch_to_plugin_outcome(
                    "tap_user_export",
                    &json!({"user_id": "not-a-uuid"}).to_string(),
                    plugin,
                    state,
                )
                .await;
            assert!(
                matches!(outcome, trovato_kernel::tap::DispatchOutcome::Failed(_)),
                "{plugin}: a failed read must not look like an empty export: {outcome:?}"
            );
        }
    });
}

#[test]
fn attachments_are_the_referenced_files_the_archive_holds() {
    run_test(async {
        let app = app().await;
        let id = user(app, "expfiles").await;
        app.ensure_conference_type().await;
        let item = Uuid::now_v7();
        let storage = app.state.files().storage().clone();
        let (kept, mentioned, unreadable) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let uri_of = |file: Uuid| format!("local://uploads/{file}.png");
        storage.write(&uri_of(kept), b"kept").await.unwrap();
        storage
            .write(&uri_of(mentioned), b"mentioned")
            .await
            .unwrap();
        let cleanup_storage = storage.clone();
        common::defer_cleanup(move || async move {
            for file in [kept, mentioned] {
                let uri = uri_of(file);
                if cleanup_storage.exists(&uri).await.unwrap() {
                    cleanup_storage.delete(&uri).await.unwrap();
                }
            }
        });
        // A stock blog post keeps its text in `field_body`; the note mentions a
        // file's id without referencing the file.
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, sticky, fields, language) \
             VALUES ($1, 'conference', 'Files', $2, 1, 1700000000, 1700000100, 0, 0, $3, 'en')",
        )
        .bind(item)
        .bind(id)
        .bind(json!({
            "field_body": {"value": "<p>Blog text</p>", "format": "filtered_html"},
            "note": format!("see {mentioned}"),
            "field_logo": [kept, unreadable],
        }))
        .execute(&app.db)
        .await
        .unwrap();
        let revision = Uuid::now_v7();
        sqlx::query("INSERT INTO item_revision (id, item_id, author_id, title, created) VALUES ($1, $2, $3, 'Files', 1)")
            .bind(revision)
            .bind(item)
            .bind(id)
            .execute(&app.db)
            .await
            .unwrap();
        sqlx::query("UPDATE item SET current_revision_id=$2 WHERE id=$1")
            .bind(item)
            .bind(revision)
            .execute(&app.db)
            .await
            .unwrap();
        for file in [kept, mentioned, unreadable] {
            sqlx::query(
                "INSERT INTO file_managed(id,owner_id,filename,uri,filemime,filesize,status,created,changed) \
                 VALUES($1,$2,'photo.png',$3,'image/png',4,1,1,1)",
            )
            .bind(file)
            .bind(id)
            .bind(format!("local://uploads/{file}.png"))
            .execute(&app.db)
            .await
            .unwrap();
        }
        let fields: serde_json::Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(item)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let mut conn = app.db.acquire().await.unwrap();
        for file in [kept, unreadable] {
            trovato_kernel::content::media::adopt_files(
                &mut conn,
                trovato_kernel::content::item_write::ItemRow {
                    id: item,
                    item_type: "conference",
                    fields: &fields,
                    menu: None,
                },
                &[file],
                &trovato_kernel::file::address::Named::default(),
                None,
                None,
            )
            .await
            .expect("give the file its media item");
        }

        drop(conn);
        let (export, names) = export_with_names(app, id).await;
        // The files' media items are the uploader's too, and exported beside it.
        let article = export["items"]
            .as_array()
            .unwrap()
            .iter()
            .find(|i| i["trovato:id"] == item.to_string())
            .expect("the item is exported");
        assert!(article["content"].as_str().unwrap().contains("Blog text"));
        assert_eq!(article["trovato:revision_id"], revision.to_string());
        let attachments = article["attachment"].as_array().unwrap();
        assert_eq!(
            attachments.len(),
            1,
            "only a referenced file the archive holds is attached: {attachments:?}"
        );
        assert_eq!(attachments[0]["type"], "Image");
        let url = attachments[0]["url"].as_str().unwrap();
        assert_eq!(url, format!("files/{kept}/photo.png"));
        assert!(
            names.iter().any(|n| n == url),
            "the link resolves in the archive"
        );
    });
}

#[test]
fn a_type_without_a_title_field_exports_a_note() {
    run_test(async {
        let app = app().await;
        let id = user(app, "expnote").await;
        let kind = format!("nt_{}", &Uuid::now_v7().simple().to_string()[20..]);
        sqlx::query("INSERT INTO item_type (type, label, has_title, plugin) VALUES ($1, 'No title', FALSE, 'test_user_export')")
            .bind(&kind)
            .execute(&app.db)
            .await
            .unwrap();
        let pool = app.db.clone();
        let cleanup_kind = kind.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item WHERE type=$1")
                .bind(&cleanup_kind)
                .execute(&pool)
                .await
                .unwrap();
            sqlx::query("DELETE FROM item_type WHERE type=$1")
                .bind(&cleanup_kind)
                .execute(&pool)
                .await
                .unwrap();
        });
        app.ensure_conference_type().await;
        for (kind, title) in [(kind.as_str(), ""), ("conference", "")] {
            sqlx::query(
                "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, sticky, fields, language) \
                 VALUES ($1, $2, $3, $4, 1, 1700000000, 1700000100, 0, 0, '{}', 'en')",
            )
            .bind(Uuid::now_v7())
            .bind(kind)
            .bind(title)
            .bind(id)
            .execute(&app.db)
            .await
            .unwrap();
        }
        let export = export_of(app, id).await;
        let kinds = |t: &str| {
            export["items"]
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["trovato:type"] == t)
                .unwrap()["type"]
                .clone()
        };
        assert_eq!(kinds(&kind), "Note");
        assert_eq!(
            kinds("conference"),
            "Article",
            "an empty title is still a titled type"
        );
    });
}
