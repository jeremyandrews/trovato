//! Refusals at MCP startup and on an already authenticated session.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use trovato_kernel::models::SiteConfig;

#[test]
fn disabling_external_agents_refuses_new_and_existing_sessions() {
    common::run_test(async {
        let ctx = common::shared_app().await;
        let server = ctx.mcp_server();
        let db = ctx.state.db();
        let previous = SiteConfig::get(db, "ai_switch").await.unwrap();
        SiteConfig::set(
            db,
            "ai_switch",
            serde_json::json!({"features_off":["external_agents"]}),
        )
        .await
        .unwrap();
        let listed = server.list_tool_models().await;
        let called = server
            .call_named("content_type_list", serde_json::json!({}))
            .await;
        let startup = std::process::Command::new(env!("CARGO_BIN_EXE_trovato-mcp"))
            .current_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
            .env("TROVATO_API_TOKEN", "test_token_for_mcp")
            .output();
        if let Some(value) = previous {
            SiteConfig::set(db, "ai_switch", value).await.unwrap();
        } else {
            SiteConfig::delete(db, "ai_switch").await.unwrap();
        }
        let startup = startup.unwrap();
        assert!(!startup.status.success());
        assert!(
            String::from_utf8_lossy(&startup.stderr).contains("AI is turned off on this site.")
        );
        for error in [listed.unwrap_err(), called.unwrap_err()] {
            assert_eq!(error.message, "AI is turned off on this site.");
        }
    });
}
