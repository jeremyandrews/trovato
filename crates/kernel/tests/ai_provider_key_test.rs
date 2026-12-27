#![allow(clippy::unwrap_used, clippy::expect_used)]
//! AI provider keys stored encrypted (B607, part 1), on a single site.
//!
//! A key typed on the provider form is the one every send carries, it can be
//! used only with the server it was given for, and it never comes back out.
//! The provider is a loopback stand-in that records the credentials of each
//! request, so "nothing is sent" is a count that stays at zero.

mod common;

use std::sync::{Arc, Mutex};

use axum::body::Body;
use axum::http::{HeaderMap, Request, StatusCode, header};
use axum::routing::{get, post};
use common::{TestApp, run_test};
use serde_json::json;
use tokio::sync::OnceCell;
use tokio_stream::StreamExt;
use trovato_kernel::config::EncryptionKey;
use trovato_kernel::models::SiteConfig;
use trovato_kernel::services::ai_provider::{
    AiCaller, AiOperationType, ChatRequest, allow_loopback_provider_for_tests,
};

/// The AI settings are one set of rows: every file that writes them takes
/// this turn.
static AI_SETTINGS: common::SiteLock = common::SiteLock::new("ai_settings");

const BASE: &str = "/admin/system/ai-providers";

/// A key no other text on a page or in a row could hold by chance.
const KEY: &str = "sk-b607-stored-plain-key-7Q4Z";

/// An app whose server can store keys.
async fn app() -> &'static TestApp {
    static APP: OnceCell<TestApp> = OnceCell::const_new();
    APP.get_or_init(|| {
        TestApp::with_config(|config| config.encryption_key = Some(EncryptionKey::from([7; 32])))
    })
    .await
}

/// A provider that records the credentials of every request it gets.
struct Stub {
    base: String,
    seen: Arc<Mutex<Vec<String>>>,
}

impl Stub {
    async fn start() -> Self {
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let record = {
            let seen = Arc::clone(&seen);
            move |headers: &HeaderMap| {
                let credentials = headers
                    .get("authorization")
                    .or_else(|| headers.get("x-api-key"))
                    .map(|v| v.to_str().unwrap().to_string())
                    .unwrap_or_default();
                seen.lock().unwrap().push(credentials);
            }
        };
        let (models, chat, embeddings) = (record.clone(), record.clone(), record);
        let router = axum::Router::new()
            .route(
                "/models",
                get(move |headers: HeaderMap| async move {
                    models(&headers);
                    axum::Json(json!({"data": []}))
                }),
            )
            .route(
                "/chat/completions",
                post(move |headers: HeaderMap, body: String| async move {
                    chat(&headers);
                    if body.contains("\"stream\":true") {
                        return "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n\
                                data: [DONE]\n\n"
                            .to_string();
                    }
                    json!({
                        "model": "stub-model",
                        "choices": [{"message": {"role": "assistant", "content": "hi"},
                                     "finish_reason": "stop"}],
                        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
                    })
                    .to_string()
                }),
            )
            .route(
                "/embeddings",
                post(move |headers: HeaderMap| async move {
                    embeddings(&headers);
                    axum::Json(json!({"data": [{"embedding": [0.5]}], "model": "stub-model"}))
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        allow_loopback_provider_for_tests(&base);
        Self { base, seen }
    }

    /// The credentials received since the last call.
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.seen.lock().unwrap())
    }
}

/// Take the AI settings for this test, empty, and put them back at its end
/// with every key it stored gone.
async fn own_settings(app: &TestApp) {
    AI_SETTINGS.hold().await;
    for key in ["ai_providers", "ai_defaults", "ai_switch"] {
        let before = SiteConfig::get(&app.db, key).await.unwrap();
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            match before {
                Some(value) => SiteConfig::set(&db, key, value).await.unwrap(),
                None => {
                    SiteConfig::delete(&db, key).await.unwrap();
                }
            }
        });
        SiteConfig::delete(&app.db, key).await.unwrap();
    }
    let db = app.db.clone();
    common::defer_cleanup(move || async move {
        sqlx::query("DELETE FROM ai_usage_log WHERE plugin_name = 'b607_key_test'")
            .execute(&db)
            .await
            .unwrap();
    });
}

/// A signed in administrator, removed when the test ends.
async fn admin(app: &TestApp) -> String {
    let name = common::username("b607key");
    let cookies = app
        .create_and_login_admin(&name, "Password123!", &format!("{name}@test.local"))
        .await;
    let db = app.db.clone();
    common::defer_cleanup(move || async move {
        sqlx::query("DELETE FROM users WHERE name = $1")
            .bind(&name)
            .execute(&db)
            .await
            .ok();
    });
    cookies
}

async fn text(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 8_000_000)
        .await
        .unwrap();
    String::from_utf8_lossy(&bytes).to_string()
}

async fn page(app: &TestApp, cookies: &str, path: &str) -> String {
    let request = Request::get(path).body(Body::empty()).unwrap();
    let response = app.request_with_cookies(request, cookies).await;
    assert_eq!(response.status(), StatusCode::OK, "{path}");
    text(response).await
}

fn hidden_value(html: &str, name: &str) -> String {
    let needle = format!(r#"name="{name}" value=""#);
    let at = html.find(&needle).expect("the form's hidden field") + needle.len();
    html[at..at + html[at..].find('"').unwrap()].to_string()
}

/// Submit the provider form at `path` with `fields` over a chat and embedding
/// provider, and return the status and the page it answers.
async fn submit(
    app: &TestApp,
    cookies: &str,
    path: &str,
    fields: &[(&str, &str)],
) -> (StatusCode, String) {
    let form = page(app, cookies, path).await;
    let body = {
        let mut body = url::form_urlencoded::Serializer::new(String::new());
        for name in ["_token", "_form_build_id"] {
            body.append_pair(name, &hidden_value(&form, name));
        }
        for (name, value) in [
            ("label", "B607 provider"),
            ("protocol", "open_ai_compatible"),
            ("enabled", "1"),
            ("op_0", "chat"),
            ("model_0", "stub-model"),
            ("op_1", "embedding"),
            ("model_1", "stub-model"),
        ] {
            body.append_pair(name, value);
        }
        body.extend_pairs(fields);
        body.finish()
    };
    let request = Request::post(path)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(Body::from(body))
        .unwrap();
    let response = app.request_with_cookies(request, cookies).await;
    (response.status(), text(response).await)
}

/// Add a provider through the form with `fields` and return its id.
async fn add(app: &TestApp, cookies: &str, fields: &[(&str, &str)]) -> String {
    let (status, html) = submit(app, cookies, &format!("{BASE}/add"), fields).await;
    assert_eq!(status, StatusCode::SEE_OTHER, "{html}");
    let providers = app.state.ai_providers().list_providers().await.unwrap();
    providers.last().expect("the added provider").id.clone()
}

async fn stored_keys(app: &TestApp, id: &str) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM ai_provider_key WHERE provider_id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// Call provider `id` every way the kernel does: a chat, a stream, an
/// embedding and the connection test. Returns whether each one succeeded.
async fn call_every_way(app: &TestApp, id: &str) -> [bool; 4] {
    let ai = app.state.ai_providers();
    let caller = AiCaller::kernel("b607_key_test", true);
    let request = ChatRequest::system_and_user("s", "u", 16);
    let chat = ai
        .resolve_provider(AiOperationType::Chat, Some(id))
        .await
        .unwrap();
    let (mut once, mut streamed) = (false, false);
    if let Some(chat) = chat {
        once = ai.chat_once(&chat, &caller, &request).await.is_ok();
        if let Ok(mut events) = ai.chat_stream(&chat, &caller, &request).await {
            while events.next().await.is_some() {}
            streamed = true;
        }
    }
    let embedding = ai
        .resolve_provider(AiOperationType::Embedding, Some(id))
        .await
        .unwrap();
    let embedded = match embedding {
        Some(resolved) => ai.embed_with(&resolved, "text", &caller).await.is_ok(),
        None => false,
    };
    let config = ai.get_provider(id).await.unwrap().unwrap();
    let tested = ai.test_connection(&config).await.success;
    [once, streamed, embedded, tested]
}

#[test]
fn the_key_typed_on_the_form_is_the_one_every_call_carries() {
    run_test(async {
        let app = app().await;
        own_settings(app).await;
        let cookies = admin(app).await;
        let stub = Stub::start().await;
        let id = add(app, &cookies, &[("base_url", &stub.base), ("api_key", KEY)]).await;

        assert_eq!(call_every_way(app, &id).await, [true; 4]);
        assert_eq!(stub.take(), vec![format!("Bearer {KEY}"); 4]);

        // A blank field keeps the key, on another path of the same server too.
        let edit = format!("{BASE}/{id}/edit");
        let moved = format!("{}/", stub.base);
        let (status, html) = submit(app, &cookies, &edit, &[("base_url", &moved)]).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{html}");
        assert_eq!(call_every_way(app, &id).await, [true; 4]);
        assert_eq!(stub.take(), vec![format!("Bearer {KEY}"); 4]);

        // Another key replaces it.
        let (status, html) = submit(
            app,
            &cookies,
            &edit,
            &[("base_url", &stub.base), ("api_key", "sk-b607-replacement")],
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{html}");
        call_every_way(app, &id).await;
        assert_eq!(stub.take(), vec!["Bearer sk-b607-replacement"; 4]);

        // Removed, the provider is one with no key.
        let (status, html) = submit(
            app,
            &cookies,
            &edit,
            &[("base_url", &stub.base), ("remove_api_key", "1")],
        )
        .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{html}");
        assert_eq!(stored_keys(app, &id).await, 0);
        call_every_way(app, &id).await;
        assert_eq!(stub.take(), vec![""; 4]);
    });
}

#[test]
fn a_provider_that_names_an_environment_variable_works_as_before() {
    run_test(async {
        let app = app().await;
        own_settings(app).await;
        let cookies = admin(app).await;
        let stub = Stub::start().await;
        // A variable every test process has; its value stands in for a key.
        let value = std::env::var("PATH").unwrap();
        let fields = [("base_url", stub.base.as_str()), ("api_key_env", "PATH")];
        let id = add(app, &cookies, &fields).await;
        assert_eq!(call_every_way(app, &id).await, [true; 4]);
        assert_eq!(stub.take(), vec![format!("Bearer {value}"); 4]);

        // A provider has one or the other: both at once is refused, and
        // naming a variable removes a stored key.
        let edit = format!("{BASE}/{id}/edit");
        let mut both = fields.to_vec();
        both.push(("api_key", KEY));
        let (status, html) = submit(app, &cookies, &edit, &both).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("not both"), "{html}");
        assert_eq!(stored_keys(app, &id).await, 0);

        let id = add(app, &cookies, &[("base_url", &stub.base), ("api_key", KEY)]).await;
        assert_eq!(stored_keys(app, &id).await, 1);
        let (status, html) = submit(app, &cookies, &format!("{BASE}/{id}/edit"), &fields).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{html}");
        assert_eq!(stored_keys(app, &id).await, 0);
    });
}

#[test]
fn a_provider_pointed_at_another_server_sends_nothing_until_the_key_is_entered_again() {
    run_test(async {
        let app = app().await;
        own_settings(app).await;
        let cookies = admin(app).await;
        let (first, second) = (Stub::start().await, Stub::start().await);
        let fields = [("base_url", first.base.as_str()), ("api_key", KEY)];
        let id = add(app, &cookies, &fields).await;
        let edit = format!("{BASE}/{id}/edit");

        // The form asks for the key again and saves nothing.
        let (status, html) = submit(app, &cookies, &edit, &[("base_url", &second.base)]).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("names another server"), "{html}");
        let saved = app.state.ai_providers().get_provider(&id).await.unwrap();
        assert_eq!(saved.unwrap().base_url, first.base);

        // Every other path writes the row; the key does not open for it.
        let mut row = SiteConfig::get(&app.db, "ai_providers")
            .await
            .unwrap()
            .unwrap();
        row[0]["base_url"] = json!(second.base);
        SiteConfig::set(&app.db, "ai_providers", row).await.unwrap();
        assert_eq!(call_every_way(app, &id).await, [false; 4]);
        assert_eq!((first.take(), second.take()), (vec![], vec![]));
        assert!(
            page(app, &cookies, BASE)
                .await
                .contains("Enter the key again")
        );
        let form = page(app, &cookies, &edit).await;
        assert!(form.contains("can no longer be read"), "{form}");

        // Entered again, it works at the new address.
        let fields = [("base_url", second.base.as_str()), ("api_key", KEY)];
        let (status, html) = submit(app, &cookies, &edit, &fields).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{html}");
        assert_eq!(call_every_way(app, &id).await, [true; 4]);
        assert_eq!(second.take().len(), 4);

        // Copied to another provider, the sealed key does not open either.
        let other = add(app, &cookies, &[("base_url", &second.base)]).await;
        sqlx::query(
            "INSERT INTO ai_provider_key (tenant_id, provider_id, sealed, last_four, sealed_with)
             SELECT tenant_id, $2, sealed, last_four, sealed_with
             FROM ai_provider_key WHERE provider_id = $1",
        )
        .bind(&id)
        .bind(&other)
        .execute(&app.db)
        .await
        .unwrap();
        assert_eq!(call_every_way(app, &other).await, [false; 4]);
        assert_eq!(second.take(), Vec::<String>::new());
    });
}

#[test]
fn a_server_with_no_encryption_key_stores_none_and_says_why() {
    run_test(async {
        static BARE: OnceCell<TestApp> = OnceCell::const_new();
        let bare = BARE
            .get_or_init(|| TestApp::with_config(|config| config.encryption_key = None))
            .await;
        own_settings(bare).await;
        let cookies = admin(bare).await;
        let stub = Stub::start().await;

        let form = page(bare, &cookies, &format!("{BASE}/add")).await;
        assert!(!form.contains(r#"name="api_key""#), "{form}");
        assert!(form.contains("ENCRYPTION_KEY"), "{form}");

        // A key posted anyway is refused, not stored and not shown back.
        let fields = [("base_url", stub.base.as_str()), ("api_key", KEY)];
        let (status, html) = submit(bare, &cookies, &format!("{BASE}/add"), &fields).await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains("cannot store a key"), "{html}");
        assert!(!html.contains(KEY));
        let providers = bare.state.ai_providers().list_providers().await.unwrap();
        assert!(providers.is_empty(), "{providers:?}");

        // A key stored while the variable was set is not sent without it, nor
        // under another one.
        let id = add(app().await, &admin(app().await).await, &fields).await;
        assert_eq!(call_every_way(bare, &id).await, [false; 4]);
        let other = TestApp::with_config(|c| c.encryption_key = Some([8; 32].into())).await;
        assert_eq!(call_every_way(&other, &id).await, [false; 4]);
        assert_eq!(stub.take(), Vec::<String>::new());
    });
}

/// Everything logged while the capturing subscriber is in place.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl std::io::Write for Captured {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn the_key_never_comes_back_out() {
    let logs = Captured::default();
    let writer = logs.clone();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::TRACE)
        .with_writer(move || writer.clone())
        .finish();
    let _logging = tracing::subscriber::set_default(subscriber);
    run_test(async {
        let app = app().await;
        own_settings(app).await;
        let cookies = admin(app).await;
        let stub = Stub::start().await;
        let fields = [("base_url", stub.base.as_str()), ("api_key", KEY)];
        let id = add(app, &cookies, &fields).await;
        call_every_way(app, &id).await;
        let sealed: Vec<u8> =
            sqlx::query_scalar("SELECT sealed FROM ai_provider_key WHERE provider_id = $1")
                .bind(&id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert!(!String::from_utf8_lossy(&sealed).contains(KEY));

        // Every screen, the page a refused submission gets, and the test's
        // JSON, which shows the last four characters at most.
        let edit = format!("{BASE}/{id}/edit");
        let list = page(app, &cookies, BASE).await;
        assert!(list.contains("ending in 7Q4Z"), "{list}");
        let form = page(app, &cookies, &edit).await;
        assert!(form.contains("ending in 7Q4Z"), "{form}");
        let refused = [("base_url", "ftp://nowhere"), ("api_key", KEY)];
        let (status, refused) = submit(app, &cookies, &edit, &refused).await;
        assert_eq!(status, StatusCode::OK);
        let test_body = format!(
            "_token={}&_form_build_id={}",
            urlencoding::encode(&hidden_value(&list, "_token")),
            urlencoding::encode(&hidden_value(&list, "_form_build_id")),
        );
        let request = Request::post(format!("{BASE}/{id}/test"))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(Body::from(test_body))
            .unwrap();
        let tested = text(app.request_with_cookies(request, &cookies).await).await;
        assert!(tested.contains("\"success\":true"), "{tested}");
        let delete = page(app, &cookies, &format!("{BASE}/{id}/delete")).await;

        // Every place a setting is kept or written out.
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT value::text FROM site_config
             UNION ALL SELECT to_jsonb(r)::text FROM config_revision r
             UNION ALL SELECT to_jsonb(f)::text FROM form_state_cache f",
        )
        .fetch_all(&app.db)
        .await
        .unwrap();
        let dir = tempfile::tempdir().unwrap();
        let storage = trovato_kernel::config_storage::DirectConfigStorage::new(app.db.clone());
        trovato_kernel::config_storage::yaml::export_config(&storage, &app.db, dir.path(), false)
            .await
            .unwrap();
        let mut exported = String::new();
        for entry in std::fs::read_dir(dir.path()).unwrap() {
            let path = entry.unwrap().path();
            if path.is_file() {
                exported.push_str(&String::from_utf8_lossy(&std::fs::read(path).unwrap()));
            }
        }
        assert!(exported.contains(&id), "the provider itself is exported");

        let sealed_forms = [
            hex::encode(&sealed),
            base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &sealed),
        ];
        let logged = String::from_utf8_lossy(&logs.0.lock().unwrap()).to_string();
        assert!(!logged.is_empty(), "the log is captured");
        for (place, content) in [
            ("list", list),
            ("form", form),
            ("refused form", refused),
            ("test answer", tested),
            ("delete page", delete),
            ("settings rows", rows.join("\n")),
            ("export", exported),
            ("log", logged),
        ] {
            assert!(!content.contains(KEY), "the {place} holds the key");
            for sealed in &sealed_forms {
                assert!(
                    !content.contains(sealed),
                    "the {place} holds the sealed key"
                );
            }
        }

        // No plugin reaches the table, and no gather lists it.
        assert!(trovato_kernel::plugin::db_policy::is_protected_table(
            "ai_provider_key"
        ));
    });
}

#[test]
fn deleting_a_provider_by_any_path_deletes_its_key() {
    run_test(async {
        let app = app().await;
        own_settings(app).await;
        let cookies = admin(app).await;
        let stub = Stub::start().await;
        let fields = [("base_url", stub.base.as_str()), ("api_key", KEY)];

        let kept = add(app, &cookies, &fields).await;
        let deleted = add(app, &cookies, &fields).await;
        assert!(
            app.state
                .ai_providers()
                .delete_provider(&deleted)
                .await
                .unwrap()
        );
        assert_eq!(stored_keys(app, &deleted).await, 0);
        assert_eq!(stored_keys(app, &kept).await, 1);

        // A config import that leaves the provider out.
        use trovato_kernel::config_storage::{ConfigEntity, ConfigStorage, DirectConfigStorage};
        DirectConfigStorage::new(app.db.clone())
            .save(&ConfigEntity::Variable {
                key: "ai_providers".into(),
                value: json!([]),
            })
            .await
            .unwrap();
        assert_eq!(stored_keys(app, &kept).await, 0);
    });
}
