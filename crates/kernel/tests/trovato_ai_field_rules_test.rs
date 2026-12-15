#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B374: an AI field rule an operator stores for `trovato_ai` is loaded and
//! applied when an item is saved.
//!
//! The plugin used to read its rules with raw SQL on `site_config`, a table the
//! raw SQL guard refuses to plugins (and with a column that does not exist), and
//! logged the refusal at debug. Every save then ran with zero rules. This test
//! drives the real compiled `trovato_ai` WASM through `ItemService::create`,
//! with the rule stored under the plugin variable `field_rules` (the key the
//! `variables` host interface and the config importer both use) and a loopback
//! provider that answers with a known string.
//!
//! Requires Postgres + Redis (the shared `TestApp`) and `trovato_ai.wasm`
//! built into `plugins/trovato_ai/` (`./scripts/ci-build-plugins.sh`).

mod common;

use std::sync::Arc;
use std::time::Duration;

use axum::routing::post;
use common::{run_test, shared_app};
use trovato_kernel::content::ItemService;
use trovato_kernel::models::{CreateItem, SiteConfig};
use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
use trovato_kernel::services::ai_provider::allow_loopback_provider_for_tests;
use trovato_kernel::tap::{RequestServices, TapDispatcher, TapRegistry, UserContext};

const ITEM_TYPE: &str = "b374_note";
const ANSWER: &str = "Summary written by the stub provider.";
/// Where the plugin variable `field_rules` of `trovato_ai` is stored.
const RULES_KEY: &str = "plugin.trovato_ai.field_rules";
const SITE_KEYS: [&str; 3] = ["ai_providers", "ai_defaults", RULES_KEY];

/// The site's AI keys and the field rules are shared: the tests take turns,
/// held across processes, and shared by every test file that changes the AI
/// settings (`SiteLock` "ai_settings").
static SERIAL: common::SiteLock = common::SiteLock::new("ai_settings");
async fn stub() -> (String, Arc<std::sync::atomic::AtomicUsize>) {
    let count = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let hits = count.clone();
    let app = axum::Router::new().route(
        "/chat/completions",
        post(move || {
            hits.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            async {
                axum::Json(serde_json::json!({
                    "model": "stub-model",
                    "choices": [{"message": {"role": "assistant", "content": ANSWER},
                                 "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2},
                }))
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    let base_url = format!("http://{addr}");
    allow_loopback_provider_for_tests(&base_url);
    (base_url, count)
}

#[test]
fn a_stored_field_rule_is_applied_on_item_save() {
    save_with_rule("on", serde_json::json!({}), true);
}

#[test]
fn disabled_field_rules_skip_the_provider_and_save_the_item() {
    for (operator, site) in [
        ("off", serde_json::json!({})),
        ("on", serde_json::json!({"emergency_off":true})),
        ("on", serde_json::json!({"features_off":["generation"]})),
    ] {
        save_with_rule(operator, site, false);
    }
}

fn save_with_rule(operator: &str, site: serde_json::Value, should_generate: bool) {
    run_test(async {
        let app = shared_app().await;
        SERIAL.hold().await;
        let (base_url, hits) = stub().await;
        let old = SiteConfig::get(&app.db, "ai_switch").await.unwrap();
        let db = app.db.clone();
        common::defer_cleanup(move || async move {
            if let Some(value) = old {
                SiteConfig::set(&db, "ai_switch", value).await.unwrap();
            } else {
                SiteConfig::delete(&db, "ai_switch").await.unwrap();
            }
        });
        SiteConfig::set(&app.db, "ai_switch", site).await.unwrap();
        let prior: Vec<(String, Option<serde_json::Value>)> = {
            let mut v = Vec::new();
            for k in SITE_KEYS {
                v.push((k.to_string(), SiteConfig::get(&app.db, k).await.unwrap()));
            }
            v
        };

        SiteConfig::set(
            &app.db,
            "ai_providers",
            serde_json::json!([{
                "id": "b374-stub", "label": "B374 stub",
                "protocol": "open_ai_compatible", "base_url": base_url,
                "api_key_env": "",
                "models": [{"operation": "chat", "model": "stub-model"}],
                "rate_limit_rpm": 0, "enabled": true,
            }]),
        )
        .await
        .unwrap();
        SiteConfig::set(
            &app.db,
            "ai_defaults",
            serde_json::json!({"chat": "b374-stub"}),
        )
        .await
        .unwrap();
        // The way an operator stores it: the plugin variable, as the config
        // importer and the `variables` host interface write it.
        SiteConfig::set(
            &app.db,
            RULES_KEY,
            serde_json::json!({"rules": [{
                "item_type": ITEM_TYPE,
                "source_field": "field_body",
                "target_field": "field_summary",
                "prompt": "Summarize: {field_body}",
            }]}),
        )
        .await
        .unwrap();

        use trovato_sdk::types::{FieldDefinition, FieldType};
        let fields = vec![
            FieldDefinition::new("field_body", FieldType::Text { max_length: None }).label("Body"),
            FieldDefinition::new("field_summary", FieldType::Text { max_length: None })
                .label("Summary"),
        ];
        let settings = serde_json::json!({"fields": serde_json::to_value(&fields).unwrap()});
        let type_created = sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings)
             VALUES ($1, 'B374 note', 'test', true, 'Title', 'core', $2)
             ON CONFLICT (type) DO NOTHING",
        )
        .bind(ITEM_TYPE)
        .bind(&settings)
        .execute(&app.db)
        .await
        .unwrap()
        .rows_affected()
            == 1;
        app.state
            .content_types()
            .replace(ITEM_TYPE, "B374 note", Some("test"), settings)
            .await
            .ok();

        let mut runtime = PluginRuntime::new(&PluginConfig::default()).unwrap();
        runtime
            .load_plugin(&common::project_root().join("plugins").join("trovato_ai"))
            .expect("load trovato_ai (run ./scripts/ci-build-plugins.sh first)");
        let runtime = Arc::new(runtime);
        let registry = Arc::new(TapRegistry::from_plugins(&runtime));
        let dispatcher = Arc::new(TapDispatcher::new(Arc::clone(&runtime), registry));
        let services = RequestServices::for_background(
            app.db.clone(),
            Some(if should_generate {
                app.state.ai_providers().clone()
            } else {
                Arc::new(
                    trovato_kernel::services::ai_provider::AiProviderService::with_operator(
                        app.db.clone(),
                        operator,
                    )
                    .unwrap(),
                )
            }),
            Some(app.state.ai_budgets().clone()),
            reqwest::Client::new(),
        )
        .with_plugin_runtime(Arc::clone(&runtime));
        let items = ItemService::new(
            app.db.clone(),
            dispatcher,
            services,
            Duration::from_secs(60),
            Default::default(),
        );

        let name = common::username("b374");
        app.create_test_admin(&name, "Password123!", &format!("{name}@test.local"))
            .await;
        let admin_id = common::user_id_of(app, &name).await;
        let admin = UserContext::administrator(
            admin_id,
            vec![
                "administer site".to_string(),
                "use ai".to_string(),
                "use ai chat".to_string(),
            ],
        );
        let created = items
            .create(
                CreateItem {
                    item_type: ITEM_TYPE.to_string(),
                    title: "A note".to_string(),
                    author_id: admin.id,
                    status: None,
                    promote: None,
                    sticky: None,
                    fields: Some(serde_json::json!({"field_body": "Some long body text."})),
                    stage_id: None,
                    language: None,
                    log: None,
                },
                &admin,
            )
            .await;

        // Clean up before asserting.
        if let Ok(item) = &created {
            sqlx::query("DELETE FROM item WHERE id = $1")
                .bind(item.id)
                .execute(&app.db)
                .await
                .ok();
        }
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(admin_id)
            .execute(&app.db)
            .await
            .ok();
        // Only a type this test created is removed, with its items.
        if type_created {
            sqlx::query("DELETE FROM item WHERE type = $1")
                .bind(ITEM_TYPE)
                .execute(&app.db)
                .await
                .expect("clean up test items");
            sqlx::query("DELETE FROM item_type WHERE type = $1")
                .bind(ITEM_TYPE)
                .execute(&app.db)
                .await
                .expect("clean up test item type");
        }
        for (k, v) in prior {
            match v {
                Some(v) => {
                    SiteConfig::set(&app.db, &k, v).await.ok();
                }
                None => {
                    sqlx::query("DELETE FROM site_config WHERE key = $1 AND tenant_id = $2")
                        .bind(&k)
                        .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
                        .execute(&app.db)
                        .await
                        .expect("clean up site config");
                }
            }
        }

        let item = created.expect("create the item");
        if should_generate {
            assert_eq!(
                item.fields["field_summary"], ANSWER,
                "the stored rule must fill the target field: {:?}",
                item.fields
            );
            assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 1);
        } else {
            assert!(
                item.fields
                    .get("field_summary")
                    .is_none_or(serde_json::Value::is_null)
            );
            assert_eq!(hits.load(std::sync::atomic::Ordering::SeqCst), 0);
        }
    });
}
