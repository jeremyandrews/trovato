//! Stage tools (B429): `list_stages`, `review_stage`, `publish_stage` and
//! `discard_from_stage`, each a permission check and one `StageService`
//! call. Listing needs `use stages`; the rest need `publish stages`.

use rmcp::ErrorData as McpError;
use rmcp::model::*;

use trovato_kernel::content::PUBLISH_STAGES;
use trovato_kernel::stage::review::{StageRequestError, StaleReview, resolution_from};
use trovato_kernel::state::AppState;
use trovato_kernel::tap::UserContext;

use crate::server::{DiscardFromStageParams, PublishStageParams, ReviewStageParams};
use crate::tools::{internal_err, require_mcp_permission, to_json};

/// A stage service error as an MCP error: a stale review carries the fresh
/// review as its data, a missing stage or entry and a refusal are invalid
/// params, anything else is internal.
fn map_err(e: anyhow::Error) -> McpError {
    if let Some(stale) = e.downcast_ref::<StaleReview>() {
        return McpError::invalid_request(
            stale.to_string(),
            serde_json::to_value(&stale.review).ok(),
        );
    }
    match e.downcast_ref::<StageRequestError>() {
        Some(StageRequestError::NotFound(m) | StageRequestError::Refused(m)) => {
            McpError::invalid_params(m.clone(), None)
        }
        None => internal_err(e),
    }
}

fn text(json: String) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(json)])
}

/// List the stages.
pub async fn list_stages(
    state: &AppState,
    user_ctx: &UserContext,
) -> Result<CallToolResult, McpError> {
    require_mcp_permission(user_ctx, "use stages")?;
    let stages = state.stage().list_stages().await.map_err(map_err)?;
    let ids: Vec<_> = stages.iter().map(|s| s.id).collect();
    let with_changes = state
        .stage()
        .stages_with_changes(&ids)
        .await
        .map_err(map_err)?;
    let out: Vec<serde_json::Value> = stages
        .iter()
        .map(|stage| {
            serde_json::json!({
                "id": stage.id,
                "machine_name": stage.machine_name,
                "label": stage.label,
                "is_live": stage.id == trovato_kernel::LIVE_STAGE_ID,
                "has_changes": with_changes.contains(&stage.id),
            })
        })
        .collect();
    Ok(text(to_json(&out)?))
}

/// Review a stage.
pub async fn review_stage(
    state: &AppState,
    user_ctx: &UserContext,
    params: ReviewStageParams,
) -> Result<CallToolResult, McpError> {
    require_mcp_permission(user_ctx, PUBLISH_STAGES)?;
    let stage = state
        .stage()
        .require_stage(&params.stage)
        .await
        .map_err(map_err)?;
    let resolution = resolution_from(
        &params.overwrite.unwrap_or_default(),
        params.cancel_on_conflict.unwrap_or(false),
    );
    let review = state
        .stage()
        .review(stage.id, user_ctx, &resolution)
        .await
        .map_err(map_err)?;
    Ok(text(to_json(&review)?))
}

/// Publish a stage as reviewed.
pub async fn publish_stage(
    state: &AppState,
    user_ctx: &UserContext,
    params: PublishStageParams,
) -> Result<CallToolResult, McpError> {
    require_mcp_permission(user_ctx, PUBLISH_STAGES)?;
    let stage = state
        .stage()
        .require_stage(&params.stage)
        .await
        .map_err(map_err)?;
    let resolution = resolution_from(
        &params.overwrite.unwrap_or_default(),
        params.cancel_on_conflict.unwrap_or(false),
    );
    let outcome = state
        .stage()
        .publish_reviewed(stage.id, user_ctx, &resolution, &params.fingerprint)
        .await
        .map_err(map_err)?;
    Ok(text(to_json(&outcome)?))
}

/// Discard one entry from a stage.
pub async fn discard_from_stage(
    state: &AppState,
    user_ctx: &UserContext,
    params: DiscardFromStageParams,
) -> Result<CallToolResult, McpError> {
    require_mcp_permission(user_ctx, PUBLISH_STAGES)?;
    let stage = state
        .stage()
        .require_stage(&params.stage)
        .await
        .map_err(map_err)?;
    let outcome = state
        .stage()
        .discard(stage.id, user_ctx, &params.entity)
        .await
        .map_err(map_err)?;
    Ok(text(to_json(&outcome)?))
}
