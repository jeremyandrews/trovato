#![allow(clippy::unwrap_used, clippy::expect_used)]
// `FieldType::File` is deprecated for new fields; its values work for all of 1.x,
// and these tests are what hold that.
#![allow(deprecated)]
//! B297d: `trovato_doc_ingest` converts an attached document into a Markdown
//! field, driven through the real wasm, the real queue worker and the real
//! routes.
//!
//! Each test makes its own content type (so mappings never collide when the
//! tests run in parallel), its own users, items and files, and removes them
//! again; [`Env::finish`] proves no row of its own is left.
//!
//! The plugin is `default_enabled = false`, so this file installs it, builds
//! its own `TestApp` and turns it off again in the database (the module stays
//! loaded in this app), as `doc_convert_plugin_test` does.
//!
//! Requires Postgres, Redis and `plugins/trovato_doc_ingest/*.wasm` (built by
//! `scripts/ci-build-plugins.sh`).

mod common;
mod doc_fixtures;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test};
use doc_fixtures::{DOCX_MIME, zip};
use serde_json::{Value, json};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::UpdateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::{RequestState, UserContext};
use trovato_sdk::types::{FieldDefinition, FieldType};
use uuid::Uuid;

const PLUGIN: &str = "trovato_doc_ingest";
const BASE: &str = "/admin/config/content/doc-ingest";
const PDF_MIME: &str = "application/pdf";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// The queue drain is global to the database, so one test at a time works the
/// plugin's queue and its tables: another test's drain would take a job this
/// one means to count. Held in every process on the database.
static SERIAL: common::SiteLock = common::SiteLock::new("plugin:trovato_doc_ingest");

/// Take this file's turn; held until the test's cleanups have run.
async fn serial() {
    SERIAL.hold().await;
}

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app()))
            .join()
            .expect("doc ingest app init thread panicked")
    })
}

async fn build_app() -> TestApp {
    trovato_test_utils::env::load_dotenv();
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&url).await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&url)
        .await
        .expect("connect for fixture setup");
    trovato_kernel::plugin::status::install_plugin(&pool, PLUGIN, "0.107.0")
        .await
        .unwrap_or_else(|e| panic!("failed to install '{PLUGIN}': {e:#}"));
    let app = TestApp::with_config(|config| {
        if std::env::var_os("PLUGINS_DIR").is_none() {
            config.plugins_dirs = vec![common::project_root().join("plugins")];
        }
    })
    .await;
    // Loaded in this app; off again so no other test binary loads it.
    sqlx::query("UPDATE plugin_status SET status = 0 WHERE name = $1")
        .bind(PLUGIN)
        .execute(&pool)
        .await
        .expect("disable the plugin for other apps");
    pool.close().await;
    app
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

const W: &str = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"";

/// A DOCX of plain paragraphs, one per entry.
fn docx_of(paragraphs: &[&str]) -> Vec<u8> {
    let mut body = String::new();
    for p in paragraphs {
        body.push_str(&format!("<w:p><w:r><w:t>{p}</w:t></w:r></w:p>"));
    }
    let xml = format!("<w:document {W}><w:body>{body}<w:sectPr/></w:body></w:document>");
    zip(&[(
        "word/document.xml",
        zip::CompressionMethod::Deflated,
        xml.as_bytes(),
    )])
}

fn admin_ctx() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// One test's content type, owner and cleanup.
struct Env {
    app: &'static TestApp,
    item_type: String,
    owner: Uuid,
    owner_name: String,
    cookies: String,
    /// Accounts made through [`Env::user`], removed with the rest.
    extras: std::sync::Arc<std::sync::Mutex<Vec<Uuid>>>,
}

impl Env {
    /// A content type with a File field `field_doc` and a long text field
    /// `field_md`, an owner who uploads, and a mapping between the two when
    /// `mapped`.
    async fn new(mapped: bool) -> Env {
        let app = app();
        let item_type = format!("dingest{}", &Uuid::now_v7().simple().to_string()[20..]);
        let fields = vec![
            FieldDefinition::new("field_doc", FieldType::File).label("Document"),
            FieldDefinition::new("field_md", FieldType::TextLong).label("Markdown"),
            FieldDefinition::new("field_note", FieldType::TextLong).label("Note"),
        ];
        let settings = json!({ "fields": serde_json::to_value(&fields).unwrap() });
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
             VALUES ($1, $1, '', true, 'Title', 'core', $2)",
        )
        .bind(&item_type)
        .bind(&settings)
        .execute(&app.db)
        .await
        .unwrap();
        app.state
            .content_types()
            .replace(&item_type, &item_type, None, settings)
            .await
            .unwrap();
        let owner_name = common::username("dingest");
        app.create_test_admin(
            &owner_name,
            "test-password-123",
            &format!("{owner_name}@example.com"),
        )
        .await;
        let owner = common::user_id_of(app, &owner_name).await;
        let cookies = app.login(&owner_name, "test-password-123").await;
        let env = Env {
            app,
            item_type,
            owner,
            owner_name,
            cookies,
            extras: Default::default(),
        };
        // Registered at creation, so a failing assert still cleans up.
        let (pool, state, ty, owner) = (
            app.db.clone(),
            app.state.clone(),
            env.item_type.clone(),
            owner,
        );
        let name = env.owner_name.clone();
        let extras = env.extras.clone();
        defer_cleanup(move || async move {
            let more = extras.lock().unwrap().clone();
            purge(&pool, &state, &ty, owner, &name, &more).await;
        });
        if mapped {
            env.map("field_doc", "field_md").await;
        }
        env
    }

    /// A second account holding `permissions`, removed with the test.
    async fn user(&self, prefix: &str, permissions: &[&str]) -> (Uuid, String) {
        let made = common::user_holding(self.app, prefix, permissions).await;
        self.extras.lock().unwrap().push(made.0);
        made
    }

    async fn map(&self, source: &str, target: &str) {
        sqlx::query(
            "INSERT INTO doc_ingest_mapping (item_type, source_field, target_field) VALUES ($1, $2, $3)",
        )
        .bind(&self.item_type)
        .bind(source)
        .bind(target)
        .execute(&self.app.db)
        .await
        .unwrap();
    }

    async fn upload(&self, name: &str, mime: &str, bytes: &[u8]) -> Uuid {
        self.app
            .state
            .files()
            .upload(self.owner, name, mime, bytes)
            .await
            .expect("upload")
            .id
    }

    async fn create(&self, status: i16, file: Option<Uuid>) -> Uuid {
        let mut fields =
            json!({ "field_note": { "value": "typed by hand", "format": "plain_text" } });
        if let Some(file) = file {
            fields["field_doc"] = json!(file.to_string());
        }
        self.app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: self.item_type.clone(),
                    title: format!("Doc item {}", Uuid::now_v7().simple()),
                    author_id: self.owner,
                    status: Some(status),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(fields),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: None,
                },
                &admin_ctx(),
            )
            .await
            .expect("create the item")
            .id
    }

    async fn replace_file(&self, item: Uuid, file: Uuid) {
        self.app
            .state
            .items()
            .update(
                item,
                UpdateItem {
                    title: None,
                    status: None,
                    promote: None,
                    sticky: None,
                    fields: Some(json!({ "field_doc": file.to_string() })),
                    log: None,
                    stage_id: None,
                    author_id: None,
                    created: None,
                },
                &admin_ctx(),
            )
            .await
            .expect("update the item");
    }

    /// The jobs waiting for this type's items.
    async fn jobs(&self) -> Vec<Value> {
        sqlx::query_scalar(
            "SELECT payload FROM plugin_queue WHERE plugin_name = $1 \
             AND payload->>'item_id' IN (SELECT id::text FROM item WHERE type = $2) ORDER BY id",
        )
        .bind(PLUGIN)
        .bind(&self.item_type)
        .fetch_all(&self.app.db)
        .await
        .unwrap()
    }

    /// Take this type's only waiting job out of the queue, unrun.
    async fn take_job(&self) -> Value {
        let mut jobs = self.jobs().await;
        assert_eq!(jobs.len(), 1, "{jobs:?}");
        let job = jobs.remove(0);
        sqlx::query("DELETE FROM plugin_queue WHERE plugin_name = $1 AND payload->>'item_id' = $2")
            .bind(PLUGIN)
            .bind(job["item_id"].as_str().unwrap())
            .execute(&self.app.db)
            .await
            .unwrap();
        job
    }

    /// Run one job's worker now, as the queue runner would (the background
    /// principal, the real services), without draining anything else.
    async fn run_job(&self, job: &Value) -> trovato_kernel::tap::DispatchOutcome {
        let state = RequestState::new(
            common::system_context(&self.app.db).await,
            self.app.state.tap_services().clone(),
        );
        self.app
            .state
            .tap_dispatcher()
            .dispatch_to_plugin_outcome("tap_queue_worker", &job.to_string(), PLUGIN, state)
            .await
    }

    async fn revisions(&self, item: Uuid) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM item_revision WHERE item_id = $1")
            .bind(item)
            .fetch_one(&self.app.db)
            .await
            .unwrap()
    }

    /// Run the queue until none of this type's jobs is left.
    async fn drain(&self) {
        for _ in 0..60 {
            self.app.state.cron().drain_plugin_queues().await.unwrap();
            if self.jobs().await.is_empty() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(250)).await;
        }
        panic!("the queue never emptied: {:?}", self.jobs().await);
    }

    /// The status row of an item's source field: (file, status, words, reason).
    async fn status(&self, item: Uuid) -> Option<(Uuid, String, Option<i32>, Option<String>)> {
        sqlx::query_as(
            "SELECT file_id, status, words, reason FROM doc_ingest_status \
             WHERE item_id = $1 AND source_field = 'field_doc'",
        )
        .bind(item)
        .fetch_optional(&self.app.db)
        .await
        .unwrap()
    }

    /// The target field: (value, format).
    async fn target(&self, item: Uuid) -> Option<(String, String)> {
        let fields: Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(item)
            .fetch_one(&self.app.db)
            .await
            .unwrap();
        let v = fields.get("field_md")?;
        Some((
            v.get("value")?.as_str()?.to_string(),
            v.get("format")?.as_str()?.to_string(),
        ))
    }

    async fn get(&self, path: &str) -> (StatusCode, String) {
        get_as(self.app, &self.cookies, path).await
    }

    /// Remove everything this test made and prove none of it is left.
    async fn finish(self) {
        // Taken before the items go, so the counts below can name them.
        let item_ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE type = $1")
            .bind(&self.item_type)
            .fetch_all(&self.app.db)
            .await
            .unwrap();
        let extras = self.extras.lock().unwrap().clone();
        purge(
            &self.app.db,
            &self.app.state,
            &self.item_type,
            self.owner,
            &self.owner_name,
            &extras,
        )
        .await;
        let strings: Vec<String> = item_ids.iter().map(|id| id.to_string()).collect();
        let mut accounts = extras.clone();
        accounts.push(self.owner);
        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM doc_ingest_mapping WHERE item_type = $1) \
                  + (SELECT count(*) FROM doc_ingest_status WHERE item_id = ANY($4)) \
                  + (SELECT count(*) FROM item WHERE type = $1) \
                  + (SELECT count(*) FROM plugin_queue WHERE plugin_name = $2 \
                        AND payload->>'item_id' = ANY($5)) \
                  + (SELECT count(*) FROM file_managed WHERE owner_id = ANY($3)) \
                  + (SELECT count(*) FROM item_type WHERE type = $1) \
                  + (SELECT count(*) FROM users WHERE id = ANY($3))",
        )
        .bind(&self.item_type)
        .bind(PLUGIN)
        .bind(&accounts)
        .bind(&item_ids)
        .bind(&strings)
        .fetch_one(&self.app.db)
        .await
        .unwrap();
        assert_eq!(left, 0, "the test left rows behind");
    }
}

/// Delete a test's items, queue jobs, mappings, files, account and type.
async fn purge(
    pool: &sqlx::PgPool,
    state: &trovato_kernel::state::AppState,
    item_type: &str,
    owner: Uuid,
    owner_name: &str,
    extras: &[Uuid],
) {
    let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE type = $1")
        .bind(item_type)
        .fetch_all(pool)
        .await
        .unwrap_or_default();
    for id in &ids {
        let _ = sqlx::query(
            "DELETE FROM plugin_queue WHERE plugin_name = $1 AND payload->>'item_id' = $2",
        )
        .bind(PLUGIN)
        .bind(id.to_string())
        .execute(pool)
        .await;
        let _ = state.items().delete(*id, &admin_ctx()).await;
        let _ = sqlx::query("DELETE FROM doc_ingest_status WHERE item_id = $1")
            .bind(id)
            .execute(pool)
            .await;
    }
    let _ = sqlx::query("DELETE FROM item WHERE type = $1")
        .bind(item_type)
        .execute(pool)
        .await;
    let _ = sqlx::query("DELETE FROM doc_ingest_mapping WHERE item_type = $1")
        .bind(item_type)
        .execute(pool)
        .await;
    let files: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM file_managed WHERE owner_id = $1")
        .bind(owner)
        .fetch_all(pool)
        .await
        .unwrap_or_default();
    for id in files {
        let _ = state.files().delete(id).await;
    }
    let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
        .bind(item_type)
        .execute(pool)
        .await;
    state.content_types().invalidate(item_type);
    let _ = sqlx::query("DELETE FROM user_roles WHERE user_id = $1")
        .bind(owner)
        .execute(pool)
        .await;
    let _ = sqlx::query("DELETE FROM users WHERE id = $1 AND name = $2")
        .bind(owner)
        .bind(owner_name)
        .execute(pool)
        .await;
    for extra in extras {
        let _ = sqlx::query("DELETE FROM user_roles WHERE user_id = $1")
            .bind(extra)
            .execute(pool)
            .await;
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(extra)
            .execute(pool)
            .await;
    }
}

async fn get_as(app: &TestApp, cookies: &str, path: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (status, String::from_utf8_lossy(&bytes).to_string())
}

async fn post_form(app: &TestApp, cookies: &str, path: &str, body: String) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::post(path)
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        format!("{location}{}", String::from_utf8_lossy(&bytes)),
    )
}

/// The hidden `_token` of the `<form>` posting to `action` on `html`.
fn token_for(html: &str, action: &str) -> String {
    let at = html
        .find(&format!("action=\"{}\"", action.replace('/', "&#x2F;")))
        .or_else(|| html.find(&format!("action=\"{action}\"")))
        .unwrap_or_else(|| panic!("no form posts to {action}"));
    let end = at + html[at..].find("</form>").unwrap();
    common::input_value_in(&html[at..end], "_token").expect("the form carries a token")
}

// ---------------------------------------------------------------------------
// Declarations
// ---------------------------------------------------------------------------

#[test]
fn the_manifest_declares_what_the_plugin_uses() {
    let dir = common::project_root().join("plugins").join(PLUGIN);
    let info = trovato_kernel::plugin::PluginInfo::parse(&dir.join(format!("{PLUGIN}.info.toml")))
        .expect("manifest");
    let caps = info.capabilities.expect("capabilities declared");
    for interface in ["doc-convert", "item-api", "queue"] {
        assert!(
            caps.host_interfaces.contains(&interface.to_string()),
            "{interface}"
        );
    }
    assert!(caps.item_background, "the worker runs from the queue");
}

// ---------------------------------------------------------------------------
// Mappings and the admin page
// ---------------------------------------------------------------------------

#[test]
fn the_admin_page_is_gated_and_lists_add_and_removes_mappings() {
    run_test(async {
        serial().await;
        let env = Env::new(false).await;
        let app = env.app;

        // A user without the permission is refused, on the page and the posts.
        let (_, plain) = env.user("dingest-plain", &["access content"]).await;
        let (status, _) = get_as(app, &plain, BASE).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        let (status, _) = post_form(app, &plain, BASE, "_token=x".to_string()).await;
        assert!(
            status == StatusCode::FORBIDDEN || status == StatusCode::UNAUTHORIZED,
            "{status}"
        );

        // A holder of the permission alone (not an administrator) gets in.
        let (_, holder) = env.user("dingest-holder", &["administer doc ingest"]).await;
        let (status, html) = get_as(app, &holder, BASE).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(html.contains("No document is converted yet"));

        // Step one offers the type; step two offers only its File and long
        // text fields, not the Note field's File nor a text field as source.
        let (_, html) = get_as(app, &holder, &format!("{BASE}?type={}", env.item_type)).await;
        let form = common::form_in(&html, "trovato_doc_ingest_add").expect("the add form");
        assert!(form.contains("value=\"field_doc\""), "{form}");
        assert!(form.contains("value=\"field_md\""), "{form}");
        let source = &form[form.find("name=\"source_field\"").unwrap()..];
        let source = &source[..source.find("</select>").unwrap()];
        assert!(!source.contains("field_md"), "a long text field as source");
        let target = &form[form.find("name=\"target_field\"").unwrap()..];
        let target = &target[..target.find("</select>").unwrap()];
        assert!(!target.contains("field_doc"), "a File field as target");

        // Add it; a mapping is enabled by default.
        let body = format!(
            "{}&item_type={}&source_field=field_doc&target_field=field_md&add=Add",
            common::form_fields(&html, "trovato_doc_ingest_add"),
            env.item_type
        );
        let (status, out) = post_form(app, &holder, BASE, body).await;
        assert!(
            status.is_redirection() || status.is_success(),
            "{status} {out}"
        );
        let enabled: bool = sqlx::query_scalar(
            "SELECT enabled FROM doc_ingest_mapping WHERE item_type = $1 AND source_field = 'field_doc'",
        )
        .bind(&env.item_type)
        .fetch_one(&app.db)
        .await
        .expect("the mapping was saved");
        assert!(enabled);

        // A File field cannot be a target: refused, nothing changed.
        let (_, html) = get_as(app, &holder, &format!("{BASE}?type={}", env.item_type)).await;
        let body = format!(
            "{}&item_type={}&source_field=field_doc&target_field=field_doc&add=Add",
            common::form_fields(&html, "trovato_doc_ingest_add"),
            env.item_type
        );
        let _ = post_form(app, &holder, BASE, body).await;
        let target: String =
            sqlx::query_scalar("SELECT target_field FROM doc_ingest_mapping WHERE item_type = $1")
                .bind(&env.item_type)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(target, "field_md");

        // It lists, and a plain user cannot remove it.
        let (_, html) = get_as(app, &holder, BASE).await;
        assert!(html.contains("Convert existing"), "{html}");
        let id: Uuid = sqlx::query_scalar("SELECT id FROM doc_ingest_mapping WHERE item_type = $1")
            .bind(&env.item_type)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let path = format!("{BASE}/{id}/remove");
        let (status, _) = post_form(app, &plain, &path, "_token=x".to_string()).await;
        assert_ne!(status, StatusCode::OK);
        let still: i64 =
            sqlx::query_scalar("SELECT count(*) FROM doc_ingest_mapping WHERE id = $1")
                .bind(id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(still, 1, "an ungranted user removed a mapping");

        let token = token_for(&html, &path);
        let (status, out) = post_form(
            app,
            &holder,
            &path,
            format!("_token={}", urlencoding::encode(&token)),
        )
        .await;
        assert!(status.is_redirection(), "{status} {out}");
        let gone: i64 = sqlx::query_scalar("SELECT count(*) FROM doc_ingest_mapping WHERE id = $1")
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(gone, 0);

        env.finish().await;
    });
}

// ---------------------------------------------------------------------------
// Enqueue
// ---------------------------------------------------------------------------

#[test]
fn an_insert_queues_one_job_and_an_unmapped_type_queues_none() {
    run_test(async {
        serial().await;
        let env = Env::new(true).await;
        let file = env.upload("a.docx", DOCX_MIME, &doc_fixtures::docx()).await;
        let item = env.create(1, Some(file)).await;

        let jobs = env.jobs().await;
        assert_eq!(jobs.len(), 1, "{jobs:?}");
        assert_eq!(jobs[0]["item_id"], item.to_string());
        assert_eq!(jobs[0]["source_field"], "field_doc");
        assert_eq!(jobs[0]["target_field"], "field_md");
        assert_eq!(jobs[0]["file_id"], file.to_string());
        let (status_file, status, _, _) = env.status(item).await.expect("a status row");
        assert_eq!((status_file, status.as_str()), (file, "queued"));

        // An item with no document queues nothing.
        let bare = env.create(1, None).await;
        assert_eq!(env.jobs().await.len(), 1);
        assert!(env.status(bare).await.is_none());

        // A save that leaves the document alone queues nothing either.
        env.app
            .state
            .items()
            .update(
                item,
                UpdateItem {
                    title: Some("Renamed".into()),
                    status: None,
                    promote: None,
                    sticky: None,
                    fields: None,
                    log: None,
                    stage_id: None,
                    author_id: None,
                    created: None,
                },
                &admin_ctx(),
            )
            .await
            .unwrap();
        assert_eq!(env.jobs().await.len(), 1, "a title edit queued a job");

        env.finish().await;

        // Without a mapping a document is left alone.
        let env = Env::new(false).await;
        let file = env.upload("b.docx", DOCX_MIME, &doc_fixtures::docx()).await;
        let item = env.create(1, Some(file)).await;
        assert!(env.jobs().await.is_empty());
        assert!(env.status(item).await.is_none());
        env.finish().await;
    });
}

#[test]
fn replacing_the_file_queues_again_and_the_old_job_is_skipped() {
    run_test(async {
        serial().await;
        let env = Env::new(true).await;
        let first = env
            .upload("one.docx", DOCX_MIME, &docx_of(&["firstversionword"]))
            .await;
        let second = env
            .upload("two.docx", DOCX_MIME, &docx_of(&["secondversionword"]))
            .await;
        let item = env.create(1, Some(first)).await;
        env.replace_file(item, second).await;

        let jobs = env.jobs().await;
        assert_eq!(jobs.len(), 2, "{jobs:?}");
        let (file, status, _, _) = env.status(item).await.unwrap();
        assert_eq!((file, status.as_str()), (second, "queued"));

        env.drain().await;

        let (text, format) = env.target(item).await.expect("the target was written");
        assert_eq!(format, "markdown");
        assert!(text.contains("secondversionword"), "{text}");
        assert!(
            !text.contains("firstversionword"),
            "the old job wrote: {text}"
        );
        let (file, status, words, _) = env.status(item).await.unwrap();
        assert_eq!((file, status.as_str()), (second, "converted"));
        assert_eq!(words, Some(1));

        // The old job delivered again, after the new one ran (the queue is at
        // least once): it finds the field holds another file and writes nothing.
        let before = env.revisions(item).await;
        let outcome = env.run_job(&jobs[0]).await;
        assert!(
            matches!(outcome, trovato_kernel::tap::DispatchOutcome::Ok(_)),
            "{outcome:?}"
        );
        assert_eq!(env.revisions(item).await, before, "the old job wrote");
        let (text_after, _) = env.target(item).await.unwrap();
        assert_eq!(text_after, text);
        assert_eq!(env.status(item).await.unwrap().0, second);

        env.finish().await;
    });
}

// ---------------------------------------------------------------------------
// The worker
// ---------------------------------------------------------------------------

#[test]
fn a_docx_converts_into_the_target_field_as_markdown_and_the_write_queues_nothing() {
    run_test(async {
        serial().await;
        let env = Env::new(true).await;
        let file = env
            .upload("report.docx", DOCX_MIME, &doc_fixtures::docx())
            .await;
        let item = env.create(1, Some(file)).await;
        // Run the one job by itself, so a job its own write queued would be
        // left in the queue for the assertion below to see.
        let job = env.take_job().await;
        let outcome = env.run_job(&job).await;
        assert!(
            matches!(outcome, trovato_kernel::tap::DispatchOutcome::Ok(_)),
            "{outcome:?}"
        );

        let (text, format) = env.target(item).await.expect("the target was written");
        assert_eq!(format, "markdown");
        assert!(text.contains("# Annual Report"), "{text}");
        let (_, status, words, reason) = env.status(item).await.unwrap();
        assert_eq!(status, "converted");
        assert!(words.unwrap() > 0);
        assert!(reason.is_none());

        // The worker's own save fired the update tap, which found the file
        // unchanged: nothing was queued, and the other fields are untouched.
        assert!(env.jobs().await.is_empty(), "the write queued a job");
        let fields: Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(item)
            .fetch_one(&env.app.db)
            .await
            .unwrap();
        assert_eq!(fields["field_note"]["value"], "typed by hand");
        assert_eq!(fields["field_doc"], file.to_string());

        // The original file is as it was.
        let stored = env.app.state.files().get(file).await.unwrap().unwrap();
        assert_eq!(stored.filemime, DOCX_MIME);

        env.finish().await;
    });
}

#[test]
fn a_pdf_with_no_text_layer_is_recorded_as_failed_and_not_retried() {
    run_test(async {
        serial().await;
        let env = Env::new(true).await;
        let file = env
            .upload("scan.pdf", PDF_MIME, &doc_fixtures::pdf_without_text())
            .await;
        let item = env.create(1, Some(file)).await;
        env.drain().await;

        let (_, status, _, reason) = env.status(item).await.unwrap();
        assert_eq!(status, "failed");
        assert!(
            reason.unwrap().contains("no text layer"),
            "the reason names the OCR case"
        );
        assert!(env.target(item).await.is_none(), "a failure wrote text");
        // The job was consumed, not left to retry or dead lettered.
        let left: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM plugin_queue WHERE plugin_name = $1 AND payload->>'item_id' = $2",
        )
        .bind(PLUGIN)
        .bind(item.to_string())
        .fetch_one(&env.app.db)
        .await
        .unwrap();
        assert_eq!(left, 0);

        env.finish().await;
    });
}

#[test]
fn a_host_failure_traps_so_the_queue_retries() {
    run_test(async {
        serial().await;
        let env = Env::new(true).await;
        let file = env
            .upload("t.docx", DOCX_MIME, &docx_of(&["transientword"]))
            .await;
        let item = env.create(1, Some(file)).await;
        let job = env.jobs().await.remove(0);
        // Take the real job out; run the same payload where the host has no
        // services, so every host call fails the way an overloaded kernel's does.
        sqlx::query("DELETE FROM plugin_queue WHERE plugin_name = $1 AND payload->>'item_id' = $2")
            .bind(PLUGIN)
            .bind(item.to_string())
            .execute(&env.app.db)
            .await
            .unwrap();
        let state = RequestState::without_services(UserContext::system_unloaded());
        let outcome = env
            .app
            .state
            .tap_dispatcher()
            .dispatch_to_plugin_outcome("tap_queue_worker", &job.to_string(), PLUGIN, state)
            .await;
        assert!(
            matches!(outcome, trovato_kernel::tap::DispatchOutcome::Failed(_)),
            "a transient failure must fail the job, got {outcome:?}"
        );
        // Nothing was recorded as failed or converted: the job will run again.
        assert_eq!(env.status(item).await.unwrap().1, "queued");
        assert!(env.target(item).await.is_none());

        env.finish().await;
    });
}

// ---------------------------------------------------------------------------
// The item form
// ---------------------------------------------------------------------------

/// POST `/system/ajax` as the page's script does: the status, the next token
/// the response carries, and the body.
async fn post_ajax(
    app: &TestApp,
    cookies: &str,
    token: &str,
    build_id: &str,
    trigger: &str,
) -> (StatusCode, String, Value) {
    let response = app
        .request_with_cookies(
            Request::post("/system/ajax")
                .header(header::CONTENT_TYPE, "application/json")
                .header("X-CSRF-Token", token)
                .body(Body::from(
                    json!({"form_build_id": build_id, "trigger": trigger, "values": {}})
                        .to_string(),
                ))
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    let next = response
        .headers()
        .get("X-CSRF-Token")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();
    let bytes = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, next, body)
}

/// The build id and the AJAX token of an item form's page.
fn form_tokens(html: &str, item_type: &str) -> (String, String) {
    let form = common::form_in(html, &format!("item_edit_{item_type}")).expect("the item form");
    let build_id = common::input_value_in(form, "_form_build_id").unwrap();
    let token = common::input_value_in(form, "_ajax_token")
        .or_else(|| common::input_value_in(form, "_token"))
        .unwrap();
    (build_id, token)
}

#[test]
fn the_item_form_shows_the_status_and_the_button_queues_again() {
    run_test(async {
        serial().await;
        let env = Env::new(true).await;
        let file = env
            .upload("f.docx", DOCX_MIME, &docx_of(&["formword"]))
            .await;
        let item = env.create(1, Some(file)).await;

        let path = format!("/admin/content/{item}/edit");
        let (status, html) = env.get(&path).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(html.contains("Markdown conversion: queued"), "{html}");

        env.drain().await;
        let (_, html) = env.get(&path).await;
        assert!(
            html.contains("Markdown conversion: converted, 1 words"),
            "{html}"
        );
        assert!(html.contains("Convert to Markdown again"));
        assert!(env.jobs().await.is_empty());

        // The button is the page's own ajax trigger; it queues the item the
        // form edits.
        let (build_id, token) = form_tokens(&html, &env.item_type);
        let trigger = "doc_ingest_reconvert:field_doc";
        assert!(
            html.contains(&format!("data-ajax-trigger=\"{trigger}\"")),
            "{html}"
        );
        let (status, _, answer) =
            post_ajax(env.app, &env.cookies, &token, &build_id, trigger).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let html = answer["commands"][0]["html"].as_str().unwrap_or("");
        assert!(html.contains("queued"), "{answer}");
        assert_eq!(env.jobs().await.len(), 1, "the button queued one job");
        env.drain().await;
        assert_eq!(env.status(item).await.unwrap().1, "converted");
        let (text, _) = env.target(item).await.unwrap();
        assert!(text.contains("formword"));

        env.finish().await;
    });
}

#[test]
fn the_button_cannot_reach_an_item_the_user_may_not_edit() {
    run_test(async {
        serial().await;
        let env = Env::new(true).await;
        let ty = env.item_type.clone();
        let (editor, cookies) = env
            .user(
                "dingest-editor",
                &["access content", &format!("edit own {ty}")],
            )
            .await;
        // Item A is the editor's own; item B is somebody else's, same type,
        // published, so the editor may view it but not edit it.
        let file_a = env
            .upload("a.docx", DOCX_MIME, &docx_of(&["editorword"]))
            .await;
        let file_b = env
            .upload("b.docx", DOCX_MIME, &docx_of(&["otherword"]))
            .await;
        let a = env
            .app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: ty.clone(),
                    title: "Editor item".into(),
                    author_id: editor,
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(json!({ "field_doc": file_a.to_string() })),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".into()),
                    log: None,
                },
                &admin_ctx(),
            )
            .await
            .unwrap()
            .id;
        let b = env.create(1, Some(file_b)).await;
        env.drain().await;
        assert!(env.jobs().await.is_empty());

        let (status, html) = get_as(env.app, &cookies, &format!("/item/{a}/edit")).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        let (build_id, token) = form_tokens(&html, &ty);

        // A trigger that names the other item is not a trigger of this plugin
        // any more: the item comes from the form, so B cannot be named.
        let forged = format!("doc_ingest_reconvert:{b}:field_doc");
        let (status, next, answer) = post_ajax(env.app, &cookies, &token, &build_id, &forged).await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        assert_eq!(answer["commands"], json!([]), "{answer}");
        assert!(env.jobs().await.is_empty(), "a forged trigger queued a job");

        // The honest trigger, with the next token, queues the form's own item
        // and only that one.
        assert!(!next.is_empty(), "the response carries the next token");
        let (status, _, answer) = post_ajax(
            env.app,
            &cookies,
            &next,
            &build_id,
            "doc_ingest_reconvert:field_doc",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{answer}");
        let jobs = env.jobs().await;
        assert_eq!(jobs.len(), 1, "{jobs:?}");
        assert_eq!(jobs[0]["item_id"], a.to_string());
        assert_eq!(jobs[0]["file_id"], file_a.to_string());
        let untouched: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM doc_ingest_status WHERE item_id = $1 AND status = 'queued'",
        )
        .bind(b)
        .fetch_one(&env.app.db)
        .await
        .unwrap();
        assert_eq!(untouched, 0, "the other item was touched");

        env.finish().await;
    });
}

// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Convert existing
// ---------------------------------------------------------------------------

#[test]
fn convert_existing_queues_a_batch_and_skips_what_is_converted() {
    run_test(async {
        serial().await;
        let env = Env::new(false).await;
        let app = env.app;
        // Three items with documents, made before any mapping existed.
        let mut items = Vec::new();
        for n in 0..3 {
            let file = env
                .upload(
                    &format!("d{n}.docx"),
                    DOCX_MIME,
                    &docx_of(&[&format!("existingword{n}")]),
                )
                .await;
            items.push(env.create(1, Some(file)).await);
        }
        assert!(env.jobs().await.is_empty());
        env.map("field_doc", "field_md").await;
        let id: Uuid = sqlx::query_scalar("SELECT id FROM doc_ingest_mapping WHERE item_type = $1")
            .bind(&env.item_type)
            .fetch_one(&app.db)
            .await
            .unwrap();

        let (_, html) = env.get(BASE).await;
        let path = format!("{BASE}/{id}/convert");
        let token = token_for(&html, &path);
        let (status, out) = post_form(
            app,
            &env.cookies,
            &path,
            format!("_token={}", urlencoding::encode(&token)),
        )
        .await;
        assert!(status.is_redirection(), "{status} {out}");
        assert_eq!(env.jobs().await.len(), 3);
        env.drain().await;
        for item in &items {
            assert_eq!(env.status(*item).await.unwrap().1, "converted");
            assert!(env.target(*item).await.unwrap().0.contains("existingword"));
        }

        // Once converted, another run queues nothing.
        let (_, html) = env.get(BASE).await;
        let token = token_for(&html, &path);
        let _ = post_form(
            app,
            &env.cookies,
            &path,
            format!("_token={}", urlencoding::encode(&token)),
        )
        .await;
        assert!(env.jobs().await.is_empty(), "a converted item was queued");

        env.finish().await;
    });
}

#[test]
fn convert_existing_follows_a_new_target_and_retries_a_failed_file() {
    run_test(async {
        serial().await;
        let env = Env::new(true).await;
        let app = env.app;
        let good = env
            .upload("g.docx", DOCX_MIME, &docx_of(&["retargetword"]))
            .await;
        let scan = env
            .upload("s.pdf", PDF_MIME, &doc_fixtures::pdf_without_text())
            .await;
        let item = env.create(1, Some(good)).await;
        let scanned = env.create(1, Some(scan)).await;
        env.drain().await;
        assert_eq!(env.status(item).await.unwrap().1, "converted");
        assert_eq!(env.status(scanned).await.unwrap().1, "failed");

        // The mapping now feeds another field.
        sqlx::query(
            "UPDATE doc_ingest_mapping SET target_field = 'field_note' WHERE item_type = $1",
        )
        .bind(&env.item_type)
        .execute(&app.db)
        .await
        .unwrap();
        let id: Uuid = sqlx::query_scalar("SELECT id FROM doc_ingest_mapping WHERE item_type = $1")
            .bind(&env.item_type)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let path = format!("{BASE}/{id}/convert");
        let (_, html) = env.get(BASE).await;
        let token = token_for(&html, &path);
        let (status, out) = post_form(
            app,
            &env.cookies,
            &path,
            format!("_token={}", urlencoding::encode(&token)),
        )
        .await;
        assert!(status.is_redirection(), "{status} {out}");
        // The converted file goes to the new field, and the failed one is tried again.
        assert_eq!(env.jobs().await.len(), 2);
        env.drain().await;
        let fields: Value = sqlx::query_scalar("SELECT fields FROM item WHERE id = $1")
            .bind(item)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert!(
            fields["field_note"]["value"]
                .as_str()
                .unwrap_or("")
                .contains("retargetword"),
            "{fields}"
        );
        assert_eq!(env.status(item).await.unwrap().1, "converted");
        assert_eq!(env.status(scanned).await.unwrap().1, "failed");

        env.finish().await;
    });
}

// ---------------------------------------------------------------------------
// Search
// ---------------------------------------------------------------------------

#[test]
fn a_word_only_in_the_document_is_found_by_search_for_who_may_view_the_item() {
    run_test(async {
        serial().await;
        let env = Env::new(true).await;
        let app = env.app;
        let word = format!("zqxdoc{}", Uuid::now_v7().simple());
        let bytes = docx_of(&["Minutes", &word]);
        let published_file = env.upload("p.docx", DOCX_MIME, &bytes).await;
        let draft_file = env.upload("d.docx", DOCX_MIME, &bytes).await;
        let published = env.create(1, Some(published_file)).await;
        let draft = env.create(0, Some(draft_file)).await;

        let word_ref = word.as_str();
        let search = |viewer: UserContext| async move {
            let word = word_ref;
            let visibility = app
                .state
                .items()
                .search_visibility(&viewer, &[LIVE_STAGE_ID])
                .await;
            let raw = app
                .state
                .search()
                .search(word, &visibility, 50, 0)
                .await
                .expect("search");
            app.state
                .items()
                .filter_search_results(raw.results, &viewer)
                .await
                .into_iter()
                .map(|r| r.id)
                .collect::<Vec<Uuid>>()
        };
        let mut reader = UserContext::anonymous();
        reader.permissions = vec!["access content".to_string()];

        // Before the job runs, the document's words are invisible.
        assert!(search(reader.clone()).await.is_empty());

        env.drain().await;

        let found = search(reader.clone()).await;
        assert!(
            found.contains(&published),
            "the document's word is searchable"
        );
        assert!(
            !found.contains(&draft),
            "a user who cannot view the item must not find it"
        );
        let found = search(admin_ctx()).await;
        assert!(found.contains(&draft), "an administrator finds the draft");

        env.finish().await;
    });
}

#[test]
fn a_repeated_job_writes_nothing() {
    run_test(async {
        serial().await;
        let env = Env::new(true).await;
        // No image: a conversion that saves images makes new files each time,
        // so its Markdown differs from one run to the next by design.
        let file = env
            .upload("same.docx", DOCX_MIME, &docx_of(&["repeatword"]))
            .await;
        let item = env.create(1, Some(file)).await;
        env.drain().await;
        let revisions = |app: &'static TestApp| async move {
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM item_revision WHERE item_id = $1")
                .bind(item)
                .fetch_one(&app.db)
                .await
                .unwrap()
        };
        let before = revisions(env.app).await;
        // The queue delivers at least once: the same job again.
        sqlx::query(
            "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at) \
             VALUES ($1, 'doc_ingest', $2, $3)",
        )
        .bind(PLUGIN)
        .bind(
            json!({"item_id": item.to_string(), "source_field": "field_doc",
                     "target_field": "field_md", "file_id": file.to_string()}),
        )
        .bind(chrono::Utc::now().timestamp())
        .execute(&env.app.db)
        .await
        .unwrap();
        env.drain().await;
        assert_eq!(revisions(env.app).await, before, "a repeat wrote again");
        assert_eq!(env.status(item).await.unwrap().1, "converted");
        assert!(env.target(item).await.unwrap().0.contains("repeatword"));

        env.finish().await;
    });
}
