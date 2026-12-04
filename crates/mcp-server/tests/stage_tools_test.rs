#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The stage tools (B429): `stage_list`, `stage_review`, `stage_publish` and
//! `stage_discard` refuse a client without the permission, and answer one
//! with it, through the kernel's `StageService`. They are registry tools, so
//! each call here goes through the MCP server's `tools/call`.

mod common;

use common::{run_test, shared_app};
use serde_json::json;
use uuid::Uuid;

use trovato_kernel::models::stage::{CreateStage, Stage};

async fn scratch_stage(ctx: &common::TestContext) -> Stage {
    let id = Uuid::now_v7().simple().to_string();
    let suffix = &id[24..];
    Stage::create(
        ctx.state.db(),
        CreateStage {
            label: format!("b429 mcp {suffix}"),
            machine_name: format!("b429_mcp_{suffix}"),
            description: None,
            visibility: None,
            is_default: None,
            weight: None,
        },
    )
    .await
    .expect("create stage")
}

async fn drop_stage(ctx: &common::TestContext, stage: &Stage) {
    sqlx::query("DELETE FROM category_tag WHERE id = $1 AND category_id = 'stages'")
        .bind(stage.id)
        .execute(ctx.state.db())
        .await
        .ok();
}

fn text_of(result: &rmcp::model::CallToolResult) -> String {
    result
        .content
        .iter()
        .filter_map(|c| c.as_text().map(|t| t.text.clone()))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Without `publish stages`, review, publish and discard are refused with a
/// permission error; without `use stages`, so is the list.
#[test]
fn stage_tools_refuse_a_client_without_the_permission() {
    run_test(async {
        let ctx = shared_app().await;
        let stage = scratch_stage(ctx).await;
        let server = ctx.unprivileged_mcp_server();

        let err = server
            .call_named("stage_list", json!({}))
            .await
            .expect_err("list needs use stages");
        assert!(err.message.contains("permission denied"), "{}", err.message);

        let err = server
            .call_named("stage_review", json!({"stage": stage.machine_name}))
            .await
            .expect_err("review needs publish stages");
        assert!(err.message.contains("publish stages"), "{}", err.message);

        let err = server
            .call_named(
                "stage_publish",
                json!({"stage": stage.machine_name, "fingerprint": "0".repeat(64)}),
            )
            .await
            .expect_err("publish needs publish stages");
        assert!(err.message.contains("publish stages"), "{}", err.message);

        let err = server
            .call_named(
                "stage_discard",
                json!({"stage": stage.machine_name, "entity": format!("item:{}", Uuid::now_v7())}),
            )
            .await
            .expect_err("discard needs publish stages");
        assert!(err.message.contains("publish stages"), "{}", err.message);

        drop_stage(ctx, &stage).await;
    });
}

/// With the permission, the list names the stage, the review carries a
/// fingerprint, and publishing an empty stage with it succeeds.
#[test]
fn stage_tools_review_and_publish_for_a_publisher() {
    run_test(async {
        let ctx = shared_app().await;
        let stage = scratch_stage(ctx).await;
        let server = ctx.mcp_server();

        let listed = server
            .call_named("stage_list", json!({}))
            .await
            .expect("list");
        assert!(text_of(&listed).contains(&stage.machine_name));

        let reviewed = server
            .call_named("stage_review", json!({"stage": stage.id.to_string()}))
            .await
            .expect("review");
        let review: serde_json::Value = serde_json::from_str(&text_of(&reviewed)).unwrap();
        let fingerprint = review["fingerprint"].as_str().unwrap().to_string();

        // Over MCP a publish is a proposal; the person applies it.
        let receipt = server
            .call_named(
                "stage_publish",
                json!({"stage": stage.machine_name, "fingerprint": fingerprint}),
            )
            .await
            .expect("publish is accepted as a proposal")
            .structured_content
            .expect("a receipt");
        let id: Uuid = receipt["proposal_id"]
            .as_str()
            .expect("proposal_id")
            .parse()
            .unwrap();
        assert_eq!(receipt["effect"], "write", "{receipt}");
        let applied =
            trovato_kernel::tools::proposals::apply(&ctx.state, ctx.admin_user.id, id, true)
                .await
                .expect("the person applies the publish");
        assert_eq!(applied.state, "applied", "{applied:?}");
        sqlx::query("DELETE FROM tool_proposal WHERE id = $1")
            .bind(id)
            .execute(ctx.state.db())
            .await
            .ok();
        let published: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM stage_publish WHERE stage_id = $1")
                .bind(stage.id)
                .fetch_one(ctx.state.db())
                .await
                .unwrap();
        assert!(published >= 1, "the publish happened when it was applied");

        sqlx::query("DELETE FROM stage_publish WHERE stage_id = $1")
            .bind(stage.id)
            .execute(ctx.state.db())
            .await
            .ok();
        drop_stage(ctx, &stage).await;
    });
}

/// A publish whose fingerprint no longer matches writes nothing and answers
/// with the fresh review as the error's data.
#[test]
fn a_stale_publish_carries_the_fresh_review() {
    run_test(async {
        let ctx = shared_app().await;
        let stage = scratch_stage(ctx).await;

        // A person at a browser runs the publish at once (over MCP it would be a
        // proposal), so the conflict reaches the caller with the fresh review.
        let err = trovato_kernel::tools::invoke(
            &ctx.state,
            &trovato_kernel::tools::Principal::session(ctx.admin_user.id),
            trovato_kernel::tools::Channel::Form,
            "stage_publish",
            json!({"stage": stage.machine_name, "fingerprint": "0".repeat(64)}),
            trovato_kernel::tools::Mode::Execute,
        )
        .await
        .expect_err("a stale fingerprint is refused");
        let err = trovato_mcp::server::to_mcp_error(&err);
        let data = err.data.expect("the error carries the fresh review");
        assert_eq!(data["stage_id"], json!(stage.id), "{data}");
        assert!(data["fingerprint"].as_str().is_some_and(|f| f.len() == 64));

        drop_stage(ctx, &stage).await;
    });
}
