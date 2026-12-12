#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The two switches that turn `/mcp` off: the site setting `mcp_enabled` and the
//! AI switch's `external_agents` feature (B419f).
//!
//! Both are site wide rows, so this file flips them in one test, one after the
//! other, and puts each back; no other file calls `/mcp`.

mod common;

use serde_json::{Value, json};
use trovato_kernel::auth_scope::TokenGrant;
use trovato_kernel::models::{SiteConfig, api_token::ApiToken};

async fn post(base: &str, raw: &str, body: Value) -> (reqwest::StatusCode, String) {
    let response = reqwest::Client::new()
        .post(format!("{base}/mcp"))
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {raw}"))
        .body(body.to_string())
        .send()
        .await
        .unwrap();
    (response.status(), response.text().await.unwrap())
}

fn initialize() -> Value {
    json!({
        "jsonrpc": "2.0", "id": 1, "method": "initialize",
        "params": {
            "protocolVersion": "2025-11-25",
            "capabilities": {},
            "clientInfo": {"name": "mcp-switch-test", "version": "1"}
        }
    })
}

async fn restore(app: &common::TestApp, key: &str, previous: Option<Value>) {
    match previous {
        Some(value) => SiteConfig::set(&app.db, key, value).await.unwrap(),
        None => {
            SiteConfig::delete(&app.db, key).await.unwrap();
        }
    }
}

#[test]
fn the_site_setting_and_the_ai_switch_each_turn_the_endpoint_off() {
    common::run_test(async {
        let app = common::TestApp::new().await;
        let served = app.serve().await;
        let (user, _) = common::user_holding(&app, "mcp_switch", &["access content"]).await;
        let (row, raw) = ApiToken::create(&app.db, user, "mcp switch test", &TokenGrant::full())
            .await
            .unwrap();
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = ApiToken::delete(&pool, row.id, user).await;
        });

        let (status, _) = post(&served.base_url, &raw, initialize()).await;
        assert_eq!(status, 200, "on by default");

        // The site setting.
        let previous = SiteConfig::get(&app.db, "mcp_enabled").await.unwrap();
        SiteConfig::set(&app.db, "mcp_enabled", json!(false))
            .await
            .unwrap();
        let (off, _) = post(&served.base_url, &raw, initialize()).await;
        restore(&app, "mcp_enabled", previous).await;
        assert_eq!(off, 404);
        assert_eq!(post(&served.base_url, &raw, initialize()).await.0, 200);

        // The AI switch's external agents feature refuses a new session.
        let previous = SiteConfig::get(&app.db, "ai_switch").await.unwrap();
        SiteConfig::set(
            &app.db,
            "ai_switch",
            json!({"features_off": ["external_agents"]}),
        )
        .await
        .unwrap();
        let (_, body) = post(&served.base_url, &raw, initialize()).await;
        restore(&app, "ai_switch", previous).await;
        assert!(body.contains("AI is turned off on this site."), "{body}");
    });
}
