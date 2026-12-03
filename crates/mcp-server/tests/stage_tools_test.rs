#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The stage tools (B429): `list_stages`, `review_stage`, `publish_stage` and
//! `discard_from_stage` refuse a client without the permission, and answer
//! one with it, through the kernel's `StageService`.

mod common;

use common::{run_test, shared_app};
use uuid::Uuid;

use trovato_kernel::models::stage::{CreateStage, Stage};
use trovato_mcp::server::{DiscardFromStageParams, PublishStageParams, ReviewStageParams};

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
        let user = &ctx.unprivileged_user_ctx;

        let err = trovato_mcp::tools::stages::list_stages(&ctx.state, user)
            .await
            .expect_err("list needs use stages");
        assert!(err.message.contains("permission denied"), "{}", err.message);

        let err = trovato_mcp::tools::stages::review_stage(
            &ctx.state,
            user,
            ReviewStageParams {
                stage: stage.machine_name.clone(),
                overwrite: None,
                cancel_on_conflict: None,
            },
        )
        .await
        .expect_err("review needs publish stages");
        assert!(err.message.contains("publish stages"), "{}", err.message);

        let err = trovato_mcp::tools::stages::publish_stage(
            &ctx.state,
            user,
            PublishStageParams {
                stage: stage.machine_name.clone(),
                fingerprint: "0".repeat(64),
                overwrite: None,
                cancel_on_conflict: None,
            },
        )
        .await
        .expect_err("publish needs publish stages");
        assert!(err.message.contains("publish stages"), "{}", err.message);

        let err = trovato_mcp::tools::stages::discard_from_stage(
            &ctx.state,
            user,
            DiscardFromStageParams {
                stage: stage.machine_name.clone(),
                entity: format!("item:{}", Uuid::now_v7()),
            },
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
        let admin = &ctx.admin_user_ctx;

        let listed = trovato_mcp::tools::stages::list_stages(&ctx.state, admin)
            .await
            .expect("list");
        assert!(text_of(&listed).contains(&stage.machine_name));

        let reviewed = trovato_mcp::tools::stages::review_stage(
            &ctx.state,
            admin,
            ReviewStageParams {
                stage: stage.id.to_string(),
                overwrite: None,
                cancel_on_conflict: None,
            },
        )
        .await
        .expect("review");
        let review: serde_json::Value = serde_json::from_str(&text_of(&reviewed)).unwrap();
        let fingerprint = review["fingerprint"].as_str().unwrap().to_string();

        let published = trovato_mcp::tools::stages::publish_stage(
            &ctx.state,
            admin,
            PublishStageParams {
                stage: stage.machine_name.clone(),
                fingerprint,
                overwrite: None,
                cancel_on_conflict: None,
            },
        )
        .await
        .expect("publish");
        let outcome: serde_json::Value = serde_json::from_str(&text_of(&published)).unwrap();
        assert_eq!(outcome["result"]["success"], true, "{outcome}");

        sqlx::query("DELETE FROM stage_publish WHERE stage_id = $1")
            .bind(stage.id)
            .execute(ctx.state.db())
            .await
            .ok();
        drop_stage(ctx, &stage).await;
    });
}
