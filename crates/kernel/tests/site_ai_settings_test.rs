#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every AI setting is the site's own (B607, part 2).
//!
//! Hosted sites A and B stand beside a network that has a provider and a key
//! of its own. A's owner adds a key on A's own host: A's work spends it, B has
//! no AI at all, and the network spends its own. Each provider is a loopback
//! stand-in recording the credentials of every request, so "sends nothing" is
//! a count that stays at zero.

mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::ai_stub::Stub;
use common::own_site::{NETWORK_HOST, OwnSite, host_app, own_site};
use common::run_test;
use serde_json::{Value, json};
use tokio_stream::StreamExt;
use trovato_kernel::content::ItemService;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItem, SiteConfig, UpdateItem, User};
use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
use trovato_kernel::services::ai_provider::{
    AiCaller, AiOperationType, ChatRequest, KeyChange, ProviderKey,
};
use trovato_kernel::services::site_roles;
use trovato_kernel::tap::{RequestServices, RequestState, TapDispatcher, TapRegistry, UserContext};
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

/// The network's AI settings are one set of rows: every file that writes them
/// takes this turn.
static AI_SETTINGS: common::SiteLock = common::SiteLock::new("ai_settings");

const PROVIDERS: &str = "/admin/system/ai-providers";
const PASSWORD: &str = "Password123!";
const KEY_A: &str = "sk-b607-site-a-key-4T8W";
const KEY_NETWORK: &str = "sk-b607-network-key-9L2M";
/// The network's provider.
const NETWORK_ID: &str = "b607-network";
/// What a site with no provider is told.
const NO_PROVIDER: &str = "This site has no AI provider, so it has no AI.";

// ---------------------------------------------------------------------------
// The three hosts
// ---------------------------------------------------------------------------

/// The scope work on the network's own host runs in.
const NETWORK: Scope = Scope {
    tenant: DEFAULT_TENANT_ID,
    network_host: true,
};

async fn on_network<F: std::future::Future>(work: F) -> F::Output {
    tenant_scope::scope(NETWORK, Box::pin(work)).await
}

/// A provider row for `base`, serving chat and embeddings.
fn provider(id: &str, base: &str, env: &str) -> Value {
    json!({"id": id, "label": id, "protocol": "open_ai_compatible", "base_url": base,
           "api_key_env": env, "rate_limit_rpm": 0, "enabled": true,
           "models": [{"operation": "chat", "model": "stub-model"},
                      {"operation": "embedding", "model": "stub-model"}]})
}

/// Give the network a provider with [`KEY_NETWORK`] until the test ends, and
/// put its AI settings back then.
async fn network_provider() -> Stub {
    AI_SETTINGS.hold().await;
    let db = &host_app().db;
    for key in [
        "ai_providers",
        "ai_defaults",
        "ai_switch",
        "ai_token_budgets",
    ] {
        let before = SiteConfig::get(db, key).await.unwrap();
        let db = db.clone();
        common::defer_cleanup(move || async move {
            match before {
                Some(value) => SiteConfig::set(&db, key, value).await.unwrap(),
                None => {
                    SiteConfig::delete(&db, key).await.unwrap();
                }
            }
        });
        SiteConfig::delete(&host_app().db, key).await.unwrap();
    }
    let db = db.clone();
    common::defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM ai_usage_log WHERE provider_id = $1",
            "DELETE FROM ai_provider_key WHERE provider_id = $1",
        ] {
            sqlx::query(sql)
                .bind(NETWORK_ID)
                .execute(&db)
                .await
                .unwrap();
        }
    });
    let stub = Stub::start().await;
    let config = serde_json::from_value(provider(NETWORK_ID, &stub.base, "")).unwrap();
    on_network(host_app().state.ai_providers().save_provider_with_key(
        config,
        KeyChange::Set(ProviderKey::parse(KEY_NETWORK).unwrap()),
    ))
    .await
    .unwrap();
    SiteConfig::set(
        &host_app().db,
        "ai_defaults",
        json!({"chat": NETWORK_ID, "embedding": NETWORK_ID}),
    )
    .await
    .unwrap();
    stub
}

/// Somebody at a browser on one host.
struct Browser {
    host: String,
    ip: String,
    cookies: String,
}

impl Browser {
    fn anonymous(host: &str) -> Self {
        Self {
            host: host.to_string(),
            ip: common::test_ip_for(&Uuid::now_v7().to_string()),
            cookies: String::new(),
        }
    }

    async fn sign_in(host: &str, name: &str) -> Self {
        let mut browser = Self::anonymous(host);
        let request = Request::post("/user/login/json")
            .header(header::HOST, host)
            .header("content-type", "application/json")
            .header("x-forwarded-for", &browser.ip)
            .body(Body::from(
                json!({"username": name, "password": PASSWORD}).to_string(),
            ))
            .unwrap();
        let response = host_app().request(request).await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "sign {name} in on {host}"
        );
        browser.cookies = common::extract_cookies(&response);
        browser
    }

    async fn send(
        &self,
        request: axum::http::request::Builder,
        body: String,
    ) -> (StatusCode, String) {
        let request = request
            .header(header::HOST, &self.host)
            .header("x-forwarded-for", &self.ip)
            .body(Body::from(body))
            .unwrap();
        let response = host_app()
            .request_with_cookies(request, &self.cookies)
            .await;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 8_000_000)
            .await
            .unwrap();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn get(&self, path: &str) -> (StatusCode, String) {
        self.send(
            Request::get(path).header("accept", "text/html"),
            String::new(),
        )
        .await
    }

    async fn page(&self, path: &str) -> String {
        let (status, body) = self.get(path).await;
        assert_eq!(status, StatusCode::OK, "{path} on {}: {body}", self.host);
        body
    }

    /// Post `fields` to `action` with the token and build id of `page`.
    async fn post(
        &self,
        page: &str,
        action: &str,
        fields: &[(&str, &str)],
    ) -> (StatusCode, String) {
        let html = self.page(page).await;
        let body = {
            let mut body = url::form_urlencoded::Serializer::new(String::new());
            for name in ["_token", "_form_build_id", "_form_id"] {
                if let Some(value) = common::input_value_in(&html, name) {
                    body.append_pair(name, &value);
                }
            }
            body.extend_pairs(fields);
            body.finish()
        };
        self.send(
            Request::post(action).header(header::CONTENT_TYPE, "application/x-www-form-urlencoded"),
            body,
        )
        .await
    }

    /// Post the form `form_id` of the page `html` to `action`.
    async fn post_form(
        &self,
        html: &str,
        form_id: &str,
        action: &str,
        fields: &[(&str, &str)],
    ) -> (StatusCode, String) {
        let mut body = common::form_fields(html, form_id);
        for (name, value) in fields {
            body.push_str(&format!("&{name}={}", urlencoding::encode(value)));
        }
        self.send(
            Request::post(action).header(header::CONTENT_TYPE, "application/x-www-form-urlencoded"),
            body,
        )
        .await
    }

    /// Turn AI off on this host, in its two steps.
    async fn turn_ai_off(&self, reason: &str) {
        let page = self.page("/admin/system/ai").await;
        let (status, confirm) = self
            .post_form(
                &page,
                "ai_switch_off_form",
                "/admin/system/ai/off",
                &[("reason", reason)],
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{confirm}");
        let (status, body) = self
            .post_form(
                &confirm,
                "ai_switch_confirm_form",
                "/admin/system/ai/off/confirm",
                &[],
            )
            .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
    }

    /// Submit the provider form at `path`.
    async fn save_provider(&self, path: &str, fields: &[(&str, &str)]) -> (StatusCode, String) {
        let mut all = vec![
            ("label", "B607 site provider"),
            ("protocol", "open_ai_compatible"),
            ("enabled", "1"),
            ("op_0", "chat"),
            ("model_0", "stub-model"),
            ("op_1", "embedding"),
            ("model_1", "stub-model"),
        ];
        all.extend_from_slice(fields);
        self.post(path, path, &all).await
    }

    /// Ask for a query expansion, which needs `use ai` and a provider. Each
    /// question is new, so no answer comes from the cache.
    async fn ask_ai(&self) -> StatusCode {
        let html = self.page("/").await;
        let token = html
            .split_once(r#"name="csrf-token" content=""#)
            .and_then(|(_, rest)| rest.split_once('"'))
            .map_or(String::new(), |(token, _)| token.to_string());
        let request = Request::post("/api/v1/search/expand")
            .header("content-type", "application/json")
            .header("x-csrf-token", token);
        let body = json!({"query": format!("b607 {}", Uuid::now_v7().simple())}).to_string();
        self.send(request, body).await.0
    }

    /// Give `role` exactly the permissions of `wanted` among `within`, on the
    /// site's Permissions page.
    async fn grant(&self, role: Uuid, within: &[&str], wanted: &[&str]) {
        let page = format!("/admin/people/permissions?role={role}");
        let role = role.to_string();
        let mut fields = vec![("role".to_string(), role.clone())];
        for (i, name) in within.iter().enumerate() {
            fields.push((format!("permname_{i}"), (*name).to_string()));
            if wanted.contains(name) {
                fields.push((format!("perm_{i}_{role}"), "1".to_string()));
            }
        }
        let fields: Vec<(&str, &str)> = fields
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect();
        let (status, body) = self.post(&page, "/admin/people/permissions", &fields).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
    }
}

/// The site's owner, signed in on the site's host.
async fn owner(site: &OwnSite) -> Browser {
    let id: Uuid =
        sqlx::query_scalar("SELECT id FROM users WHERE tenant_id = $1 AND name = 'owner'")
            .bind(site.tenant)
            .fetch_one(&host_app().db)
            .await
            .unwrap();
    User::update_password(&host_app().db, id, PASSWORD)
        .await
        .unwrap();
    Browser::sign_in(&site.host, "owner").await
}

/// The ids of a site's own providers.
async fn providers_of(site: &OwnSite) -> Vec<String> {
    SiteConfig::get_own_for_tenant(&host_app().db, "ai_providers", site.tenant)
        .await
        .unwrap()
        .and_then(|v| v.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .map(|p| p["id"].as_str().unwrap().to_string())
        .collect()
}

/// Write a setting as `tenant`'s own row.
async fn set_on(tenant: Uuid, key: &str, value: Value) -> anyhow::Result<()> {
    SiteConfig::set_for_tenant(&host_app().db, key, value, tenant).await
}

async fn keys_of(tenant: Uuid) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM ai_provider_key WHERE tenant_id = $1")
        .bind(tenant)
        .fetch_one(&host_app().db)
        .await
        .unwrap()
}

/// Have `site`'s owner add a provider at `base` with [`KEY_A`]; its id.
async fn add_provider(site: &OwnSite, owner: &Browser, base: &str) -> String {
    let (status, html) = owner
        .save_provider(
            &format!("{PROVIDERS}/add"),
            &[("base_url", base), ("api_key", KEY_A)],
        )
        .await;
    assert_eq!(status, StatusCode::SEE_OTHER, "{html}");
    let ids = providers_of(site).await;
    assert_eq!(ids.len(), 1, "the provider is the site's own row");
    ids[0].clone()
}

/// Two sites, a network with a provider, and A's owner and provider.
struct Hosts {
    network: Stub,
    a: OwnSite,
    b: OwnSite,
    stub_a: Stub,
    owner_a: Browser,
    id_a: String,
}

async fn hosts() -> Hosts {
    let network = network_provider().await;
    let a = own_site("b607a").await;
    let b = own_site("b607b").await;
    let stub_a = Stub::start().await;
    let owner_a = owner(&a).await;
    let id_a = format!("b607-{}", a.tenant);
    a.within(async {
        let ai = host_app().state.ai_providers();
        let mut row = provider(&id_a, &stub_a.base, "");
        row["label"] = json!("B607 site provider");
        ai.save_provider_with_key(
            serde_json::from_value(row).unwrap(),
            KeyChange::Set(ProviderKey::parse(KEY_A).unwrap()),
        )
        .await
        .unwrap();
        for op in [AiOperationType::Chat, AiOperationType::Embedding] {
            ai.set_default(op, &id_a).await.unwrap();
        }
    })
    .await;
    // The connection test a save may make is not what is counted.
    stub_a.take();
    network.take();
    Hosts {
        network,
        a,
        b,
        stub_a,
        owner_a,
        id_a,
    }
}

impl Hosts {
    /// The credentials A's and the network's provider received since last
    /// asked, as `(A's, the network's)`.
    fn sent(&self) -> (Vec<String>, Vec<String>) {
        (self.stub_a.take(), self.network.take())
    }
}

/// `n` requests carrying `key`.
fn carrying(key: &str, n: usize) -> Vec<String> {
    vec![format!("Bearer {key}"); n]
}

/// Chat, stream and embed through whatever provider the scope has. How many
/// were sent and answered.
async fn call_every_way() -> usize {
    let ai = host_app().state.ai_providers();
    let caller = AiCaller::kernel("b607_site_test", true);
    let request = ChatRequest::system_and_user("s", "u", 16);
    let mut answered = 0;
    if let Some(chat) = ai
        .resolve_provider(AiOperationType::Chat, None)
        .await
        .unwrap()
    {
        answered += usize::from(ai.chat_once(&chat, &caller, &request).await.is_ok());
        if let Ok(mut events) = ai.chat_stream(&chat, &caller, &request).await {
            while events.next().await.is_some() {}
            answered += 1;
        }
    }
    answered + usize::from(matches!(ai.embed("text", &caller).await, Ok(Some(_))))
}

/// A dispatcher over `plugin` alone, and the services it runs with.
fn plugin(name: &str) -> (Arc<TapDispatcher>, RequestServices) {
    let mut runtime = PluginRuntime::new(&PluginConfig::default()).unwrap();
    runtime
        .load_plugin(&common::project_root().join("plugins").join(name))
        .unwrap_or_else(|e| panic!("load {name} (./scripts/ci-build-plugins.sh): {e:#}"));
    let runtime = Arc::new(runtime);
    let registry = Arc::new(TapRegistry::from_plugins(&runtime));
    let app = host_app();
    let services = RequestServices::for_background(
        app.db.clone(),
        Some(app.state.ai_providers().clone()),
        Some(app.state.ai_budgets().clone()),
        reqwest::Client::new(),
    )
    .with_plugin_runtime(Arc::clone(&runtime));
    (Arc::new(TapDispatcher::new(runtime, registry)), services)
}

/// What the background plugin's `ai-request` answered in the current scope.
async fn plugin_asks(input: &str) -> String {
    let (dispatcher, services) = plugin("test_ai_background");
    dispatcher
        .dispatch_to_plugin(
            "tap_cron",
            input,
            "test_ai_background",
            RequestState::new(UserContext::system_unloaded(), services),
        )
        .await
        .unwrap()
        .output
}

// ---------------------------------------------------------------------------
// Whose key is spent
// ---------------------------------------------------------------------------

#[test]
fn each_host_spends_its_own_key_and_a_site_without_one_sends_nothing() {
    run_test(async {
        let h = hosts().await;
        assert_eq!(h.a.within(call_every_way()).await, 3);
        assert_eq!(h.sent(), (carrying(KEY_A, 3), vec![]));

        assert_eq!(h.b.within(call_every_way()).await, 0);
        assert_eq!(h.sent(), (vec![], vec![]), "B has no AI");

        assert_eq!(on_network(call_every_way()).await, 3);
        assert_eq!(h.sent(), (vec![], carrying(KEY_NETWORK, 3)));

        // No page of A's shows the key, and none names the network's provider.
        for path in [
            PROVIDERS.to_string(),
            format!("{PROVIDERS}/{}/edit", h.id_a),
            "/admin/system/ai".to_string(),
            "/admin/system/ai-budgets".to_string(),
            "/admin/system/ai-chat".to_string(),
            "/admin/system/ai-assistant".to_string(),
        ] {
            let html = h.owner_a.page(&path).await;
            for secret in [KEY_A, KEY_NETWORK, NETWORK_ID, h.network.base.as_str()] {
                assert!(!html.contains(secret), "{path} shows {secret}");
            }
        }
    });
}

/// The whole of what an owner does: add a provider with a key on the site's
/// own host. The network's stays as it was.
#[test]
fn an_owner_who_adds_a_key_on_the_form_has_ai() {
    run_test(async {
        let network = network_provider().await;
        let site = own_site("b607form").await;
        let owner = owner(&site).await;
        assert_eq!(site.within(call_every_way()).await, 0);
        let stub = Stub::start().await;
        add_provider(&site, &owner, &stub.base).await;
        assert_eq!(site.within(call_every_way()).await, 3);
        assert_eq!(stub.take(), carrying(KEY_A, 3));
        assert_eq!(keys_of(site.tenant).await, 1);
        assert_eq!(network.take(), Vec::<String>::new());
        let theirs = SiteConfig::get(&host_app().db, "ai_providers")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(theirs.as_array().unwrap().len(), 1, "{theirs}");
    });
}

#[test]
fn work_in_the_background_spends_the_key_of_the_site_it_is_for() {
    run_test(async {
        let h = hosts().await;

        // A plugin's queue job or cron turn runs in its site's scope.
        let on_a = tenant_scope::for_job(Some(h.a.tenant), plugin_asks("{}")).await;
        assert!(on_a.contains("\"ok\""), "{on_a}");
        assert_eq!(h.sent(), (carrying(KEY_A, 1), vec![]));
        let on_b = tenant_scope::for_job(Some(h.b.tenant), plugin_asks("{}")).await;
        assert!(on_b.contains("ai_code"), "{on_b}");
        assert_eq!(h.sent(), (vec![], vec![]));
    });
}

/// Network wide work that saves a site's item, as a job or a command without a
/// site does: the plugin asked on the save works for the item's site.
#[test]
fn a_sites_item_saved_by_network_wide_work_spends_that_sites_key() {
    run_test(async {
        let h = hosts().await;
        let rules = json!([{"item_type": "page", "source_field": "source",
            "target_field": "target", "behavior": "always_update", "prompt": "{source}"}]);
        let app = host_app();
        let key = "plugin.trovato_ai.field_rules";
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
        SiteConfig::set(&app.db, key, rules.clone()).await.unwrap();
        let (dispatcher, services) = plugin("trovato_ai");
        let items = ItemService::new(
            app.db.clone(),
            dispatcher,
            services,
            Duration::from_secs(60),
            Default::default(),
        );
        let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".into()]);
        for (site, expected) in [(&h.a, 1), (&h.b, 0)] {
            set_on(site.tenant, key, rules.clone()).await.unwrap();
            let item = site
                .within(app.state.items().create(
                    CreateItem {
                        item_type: "page".into(),
                        title: "b607".into(),
                        author_id: Uuid::nil(),
                        status: Some(1),
                        fields: Some(json!({"source": "words"})),
                        stage_id: None,
                        promote: None,
                        sticky: None,
                        language: None,
                        log: None,
                    },
                    &admin,
                ))
                .await
                .unwrap();
            h.sent();
            items
                .update(
                    item.id,
                    serde_json::from_value::<UpdateItem>(
                        json!({"fields": {"source": "other words"}}),
                    )
                    .unwrap(),
                    &admin,
                )
                .await
                .unwrap();
            assert_eq!(h.sent(), (carrying(KEY_A, expected), vec![]));
        }
    });
}

#[test]
fn a_provider_of_another_host_is_not_found_anywhere() {
    run_test(async {
        let h = hosts().await;
        // B has a provider of its own, so every form is there to misuse.
        let owner_b = owner(&h.b).await;
        let stub_b = Stub::start().await;
        let id_b = add_provider(&h.b, &owner_b, &stub_b.base).await;
        stub_b.take();
        let fields = [
            ("label", "taken over"),
            ("protocol", "open_ai_compatible"),
            ("base_url", stub_b.base.as_str()),
            ("api_key", KEY_A),
        ];
        for id in [h.id_a.as_str(), NETWORK_ID] {
            for action in ["edit", "delete"] {
                let (status, _) = owner_b.get(&format!("{PROVIDERS}/{id}/{action}")).await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{action}");
                // The form of B's own provider, posted to the other's address.
                let own = owner_b.page(&format!("{PROVIDERS}/{id_b}/{action}")).await;
                let form = format!(
                    "ai_provider_{}",
                    if action == "edit" {
                        "form"
                    } else {
                        "delete_form"
                    }
                );
                let (status, body) = owner_b
                    .post_form(&own, &form, &format!("{PROVIDERS}/{id}/{action}"), &fields)
                    .await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{action}: {body}");
            }
            let list = owner_b.page(PROVIDERS).await;
            let (status, body) = owner_b
                .post_form(
                    &list,
                    "ai_provider_test_form",
                    &format!("{PROVIDERS}/{id}/test"),
                    &[],
                )
                .await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
            assert!(body.contains("Provider not found."), "{body}");
            // Named by a plugin or by kernel code, it is no provider.
            h.b.within(async {
                let ai = host_app().state.ai_providers();
                assert!(ai.get_provider(id).await.unwrap().is_none());
                for op in [AiOperationType::Chat, AiOperationType::Embedding] {
                    assert!(ai.resolve_provider(op, Some(id)).await.unwrap().is_none());
                }
            })
            .await;
            // Chosen as a default, by a hand made post, it is not kept.
            let list = owner_b.page(PROVIDERS).await;
            let (status, body) = owner_b
                .post_form(
                    &list,
                    "ai_provider_defaults_form",
                    &format!("{PROVIDERS}/defaults"),
                    &[("default_chat", id)],
                )
                .await;
            assert!(!status.is_server_error(), "{body}");
            let kept = SiteConfig::get_own_for_tenant(&host_app().db, "ai_defaults", h.b.tenant)
                .await
                .unwrap()
                .unwrap_or_default();
            assert!(!kept.to_string().contains(id), "{kept}");
        }
        assert_eq!(h.sent(), (vec![], vec![]));
        assert_eq!(stub_b.take(), Vec::<String>::new());
        assert_eq!(providers_of(&h.a).await, vec![h.id_a.clone()]);
        assert_eq!(h.a.within(call_every_way()).await, 3, "A's still works");
    });
}

/// While AI is off on a site, a plugin's own HTTP calls reach neither the
/// site's AI provider nor the network's, and one site's answer is never
/// another's.
#[test]
fn a_plugins_own_requests_are_kept_from_the_sites_provider_and_the_networks() {
    run_test(async {
        let _network = network_provider().await;
        let a = own_site("b607a").await;
        let b = own_site("b607b").await;
        let db = &host_app().db;
        SiteConfig::set(
            db,
            "ai_providers",
            json!([provider(NETWORK_ID, "https://network-ai.invalid/v1", "")]),
        )
        .await
        .unwrap();
        set_on(
            a.tenant,
            "ai_providers",
            json!([provider("b607a", "https://site-a-ai.invalid/v1", "")]),
        )
        .await
        .unwrap();
        for site in [&a, &b] {
            set_on(site.tenant, "ai_switch", json!({"emergency_off": true}))
                .await
                .unwrap();
        }
        let refused = async |tenant: Uuid, host: &str| {
            let ask = json!({"http_url": format!("https://{host}/v1/models")}).to_string();
            let answer = tenant_scope::for_job(Some(tenant), plugin_asks(&ask)).await;
            let answer: Value = serde_json::from_str(&answer).unwrap();
            answer["http_code"] == trovato_sdk::host_errors::ERR_AI_DISABLED
        };
        // B first, then A, then B again: the answer kept for one is not the
        // other's.
        for _ in 0..2 {
            assert!(refused(b.tenant, "network-ai.invalid").await);
            assert!(!refused(b.tenant, "site-a-ai.invalid").await);
            assert!(refused(a.tenant, "network-ai.invalid").await);
            assert!(refused(a.tenant, "site-a-ai.invalid").await);
        }
    });
}

// ---------------------------------------------------------------------------
// Who may use it
// ---------------------------------------------------------------------------

/// An account of `site` holding `roles`, signed in.
async fn member(site: &OwnSite, name: &str, roles: &[&str]) -> Browser {
    let app = host_app();
    let machine: String = sqlx::query_scalar("SELECT machine_name FROM tenant WHERE id = $1")
        .bind(site.tenant)
        .fetch_one(&app.db)
        .await
        .unwrap();
    site.within(User::create(
        &app.db,
        trovato_kernel::models::CreateUser {
            name: name.to_string(),
            password: PASSWORD.to_string(),
            mail: format!("{name}-{machine}@own-site.invalid"),
            display_name: String::new(),
        },
    ))
    .await
    .unwrap();
    if !roles.is_empty() {
        site_roles::add_member(&app.db, &machine, name, roles)
            .await
            .unwrap();
    }
    Browser::sign_in(&site.host, name).await
}

async fn role_id(tenant: Uuid, machine: &str) -> Uuid {
    sqlx::query_scalar("SELECT id FROM roles WHERE tenant_id = $1 AND machine_name = $2")
        .bind(tenant)
        .bind(machine)
        .fetch_one(&host_app().db)
        .await
        .unwrap()
}

#[test]
fn only_who_the_owner_chooses_may_use_ai_on_a_site() {
    run_test(async {
        let h = hosts().await;
        // The network lets its own visitors and accounts use AI, which says
        // nothing about a site.
        let granted: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM role_permissions p JOIN roles r ON r.id = p.role_id \
             WHERE COALESCE(r.tenant_id, $1) = $1 AND p.permission = 'use ai' \
             AND r.machine_name IN ('anonymous', 'authenticated')",
        )
        .bind(DEFAULT_TENANT_ID)
        .fetch_one(&host_app().db)
        .await
        .unwrap();
        assert_eq!(granted, 2, "a default install grants `use ai` to both");

        let (status, body) = h
            .owner_a
            .post(
                "/admin/people/roles/add",
                "/admin/people/roles/add",
                &[("name", "Writers"), ("machine_name", "writers")],
            )
            .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        let writer = member(&h.a, "writer", &["writers"]).await;
        let other = member(&h.a, "other", &[]).await;
        let visitor = Browser::anonymous(&h.a.host);
        let on_b = member(&h.b, "writer", &[]).await;

        assert_eq!(h.owner_a.ask_ai().await, StatusCode::OK);
        for refused in [&writer, &other, &visitor, &on_b] {
            assert!(refused.ask_ai().await.is_client_error());
        }
        assert_eq!(h.sent(), (carrying(KEY_A, 1), vec![]));

        let ai = ["use ai", "configure ai", "view ai usage"];
        let grid = h
            .owner_a
            .page(&format!(
                "/admin/people/permissions?role={}",
                role_id(h.a.tenant, "writers").await
            ))
            .await;
        for name in ai {
            assert!(grid.contains(name), "the Permissions page lists {name}");
        }
        h.owner_a
            .grant(role_id(h.a.tenant, "writers").await, &ai, &["use ai"])
            .await;
        assert_eq!(writer.ask_ai().await, StatusCode::OK);
        for refused in [&other, &visitor, &on_b] {
            assert!(refused.ask_ai().await.is_client_error());
        }
        assert_eq!(writer.get(PROVIDERS).await.0, StatusCode::FORBIDDEN);
        assert_eq!(h.sent(), (carrying(KEY_A, 1), vec![]));

        h.owner_a
            .grant(role_id(h.a.tenant, "anonymous").await, &ai, &["use ai"])
            .await;
        assert_eq!(visitor.ask_ai().await, StatusCode::OK);
        assert!(
            Browser::anonymous(&h.b.host)
                .ask_ai()
                .await
                .is_client_error()
        );
        assert_eq!(h.sent(), (carrying(KEY_A, 1), vec![]));
    });
}

// ---------------------------------------------------------------------------
// The switch, usage and budgets
// ---------------------------------------------------------------------------

#[test]
fn a_sites_switch_stops_that_site_and_the_networks_stops_every_one() {
    run_test(async {
        let h = hosts().await;
        let switch = "/admin/system/ai";
        h.owner_a.turn_ai_off("b607 A stops").await;
        assert_eq!(h.a.within(call_every_way()).await, 0);
        assert_eq!(on_network(call_every_way()).await, 3);
        assert_eq!(h.sent(), (vec![], carrying(KEY_NETWORK, 3)));

        let (status, body) = h
            .owner_a
            .post_form(
                &h.owner_a.page(switch).await,
                "ai_switch_on_form",
                "/admin/system/ai/on",
                &[],
            )
            .await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{body}");
        assert_eq!(h.a.within(call_every_way()).await, 3);
        h.sent();

        // The network turns AI off: both stop, and A's owner cannot undo it.
        let network_admin = {
            let app = host_app();
            let name = common::username("b607net");
            app.create_test_admin(&name, PASSWORD, &format!("{name}@test.local"))
                .await;
            let db = app.db.clone();
            let gone = name.clone();
            common::defer_cleanup(move || async move {
                sqlx::query("DELETE FROM users WHERE name = $1")
                    .bind(&gone)
                    .execute(&db)
                    .await
                    .ok();
            });
            Browser::sign_in(NETWORK_HOST, &name).await
        };
        network_admin.turn_ai_off("b607 private").await;
        for _ in 0..2 {
            assert_eq!(h.a.within(call_every_way()).await, 0);
            assert_eq!(on_network(call_every_way()).await, 0);
            assert_eq!(h.sent(), (vec![], vec![]));
            let html = h.owner_a.page(switch).await;
            assert!(html.contains("turned off by the network"), "{html}");
            assert!(
                !html.contains("b607 private"),
                "the network's reason stays its own"
            );
            // The page offers no such form; a hand made post changes nothing.
            h.owner_a.post(switch, "/admin/system/ai/on", &[]).await;
        }
    });
}

#[test]
fn usage_and_budgets_on_a_site_count_that_sites_calls_only() {
    run_test(async {
        let h = hosts().await;
        h.a.within(call_every_way()).await;
        on_network(call_every_way()).await;
        let rows: Vec<(Uuid, i64)> = sqlx::query_as(
            "SELECT tenant_id, COUNT(*) FROM ai_usage_log WHERE provider_id IN ($1, $2) \
             GROUP BY tenant_id",
        )
        .bind(&h.id_a)
        .bind(NETWORK_ID)
        .fetch_all(&host_app().db)
        .await
        .unwrap();
        let count = |tenant| rows.iter().find(|r| r.0 == tenant).map_or(0, |r| r.1);
        assert!(count(h.a.tenant) >= 2, "{rows:?}");
        assert!(count(DEFAULT_TENANT_ID) >= 2, "{rows:?}");

        let budgets = host_app().state.ai_budgets();
        let since = 0;
        let on_a = h.a.within(budgets.usage_by_provider(since)).await.unwrap();
        assert!(on_a.iter().all(|u| u.provider_id == h.id_a), "one provider");
        assert_eq!(on_a.len(), 1);
        let on_b = h.b.within(budgets.usage_by_provider(since)).await.unwrap();
        assert!(on_b.is_empty(), "B used nothing");
        let on_net = on_network(budgets.usage_by_provider(since)).await.unwrap();
        assert!(on_net.iter().all(|u| u.provider_id != h.id_a));
        assert!(on_net.iter().any(|u| u.provider_id == NETWORK_ID));

        let html = h.owner_a.page("/admin/system/ai-budgets").await;
        assert!(html.contains("B607 site provider"), "{html}");
        assert!(!html.contains(NETWORK_ID));
        let html = owner(&h.b).await.page("/admin/system/ai-budgets").await;
        assert!(html.contains(NO_PROVIDER), "{html}");
        assert!(!html.contains("B607 site provider"));
    });
}

// ---------------------------------------------------------------------------
// What a site's provider may be, and what happens to it
// ---------------------------------------------------------------------------

#[test]
fn a_site_with_no_provider_is_told_so_on_each_ai_page() {
    run_test(async {
        let network = network_provider().await;
        let site = own_site("b607none").await;
        let owner = owner(&site).await;
        for path in [
            "/admin/system/ai",
            "/admin/system/ai-chat",
            "/admin/system/ai-assistant",
            "/admin/system/ai-budgets",
        ] {
            let html = owner.page(path).await;
            assert!(html.contains(NO_PROVIDER), "{path}: {html}");
            assert!(html.contains(&format!("{PROVIDERS}/add")), "{path}");
        }
        let html = owner.page(PROVIDERS).await;
        assert!(html.contains("Add provider"), "{html}");
        assert!(!html.contains(NETWORK_ID));
        assert_eq!(network.take().len(), 0);
    });
}

#[test]
fn a_site_may_not_name_an_environment_variable_or_an_unencrypted_address() {
    run_test(async {
        let network = network_provider().await;
        let site = own_site("b607env").await;
        let owner = owner(&site).await;
        let stub = Stub::start().await;
        let app = host_app();
        let add = format!("{PROVIDERS}/add");
        let form = owner.page(&add).await;
        assert!(!form.contains("api_key_env"), "the form has no such field");

        // The form.
        for fields in [
            [("base_url", stub.base.as_str()), ("api_key_env", "PATH")],
            [("base_url", "http://ai.example.com/v1"), ("api_key", KEY_A)],
        ] {
            let (status, html) = owner.save_provider(&add, &fields).await;
            assert_eq!(status, StatusCode::OK, "shown again with an error: {html}");
        }
        // The settings row, by kernel code and by a configuration import.
        let by_env = json!([provider("b607e", &stub.base, "PATH")]);
        let by_http = json!([provider("b607h", "http://ai.example.com/v1", "")]);
        for (row, name) in [(&by_env, "env"), (&by_http, "http")] {
            assert!(
                set_on(site.tenant, "ai_providers", row.clone())
                    .await
                    .is_err(),
                "{name}"
            );
            let dir = tempfile::tempdir().unwrap();
            let file = serde_yml::to_string(&json!({"key": "ai_providers", "value": row})).unwrap();
            std::fs::write(dir.path().join("variable.ai_providers.yml"), file).unwrap();
            let storage = trovato_kernel::config_storage::DirectConfigStorage::new(app.db.clone())
                .with_host_mode(true);
            let imported = site
                .within(trovato_kernel::config_storage::yaml::import_config(
                    &storage,
                    &app.db,
                    dir.path(),
                    false,
                ))
                .await;
            assert!(imported.is_err(), "{name}: the import is refused");
        }
        assert_eq!(providers_of(&site).await, Vec::<String>::new());

        // A row written past every check is never sent with.
        for row in [by_env, by_http] {
            sqlx::query(
                "INSERT INTO site_config (tenant_id, key, value) VALUES ($1, 'ai_providers', $2) \
                 ON CONFLICT (tenant_id, key) DO UPDATE SET value = EXCLUDED.value",
            )
            .bind(site.tenant)
            .bind(&row)
            .execute(&app.db)
            .await
            .unwrap();
            assert_eq!(site.within(call_every_way()).await, 0);
        }
        assert_eq!((stub.take(), network.take()), (vec![], vec![]));
    });
}

#[test]
fn deleting_a_site_removes_its_providers_keys_and_usage() {
    run_test(async {
        let h = hosts().await;
        h.a.within(call_every_way()).await;
        assert_eq!(keys_of(h.a.tenant).await, 1);
        let network_keys = keys_of(DEFAULT_TENANT_ID).await;

        // Only the tables that do not go with the tenant's own row are
        // emptied by hand: the settings and what refers to the accounts.
        let mut tx = host_app().db.begin().await.unwrap();
        for sql in common::own_site::SITE_ROWS {
            if sql.contains("FROM redirect") {
                continue;
            }
            sqlx::query(*sql)
                .bind(h.a.tenant)
                .execute(&mut *tx)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
        for table in ["ai_provider_key", "ai_usage_log", "site_config"] {
            let left: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT COUNT(*) FROM {table} WHERE tenant_id = $1"
            )))
            .bind(h.a.tenant)
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            assert_eq!(left, 0, "{table}");
        }
        tx.commit().await.unwrap();
        assert_eq!(keys_of(DEFAULT_TENANT_ID).await, network_keys);
    });
}
