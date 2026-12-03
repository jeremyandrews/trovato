//! The stage JSON API (B429): list stages, review a stage, publish what was
//! reviewed, discard an entry. Every handler checks the permission and calls
//! `StageService`; none decides anything of its own.
//!
//! Listing needs `use stages`; review, publish and discard need `publish
//! stages`. A publish whose fingerprint is stale answers `409` with the fresh
//! review under `review`.

use axum::{
    Json,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use tower_sessions::Session;
use uuid::Uuid;

use super::api::{ApiRoutes, doc};
use super::helpers::{require_csrf_header, require_permission_json, user_context_for};
use crate::content::PUBLISH_STAGES;
use crate::error::AppError;
use crate::stage::review::{StageRequestError, StaleReview, resolution_from};
use crate::state::AppState;

/// The stage JSON API, under `/api/v1`.
pub fn api() -> ApiRoutes {
    ApiRoutes::new("stages")
        .get(
            "/stages",
            list_stages,
            doc("List the stages, with whether each has changes to publish (`use stages`)"),
        )
        .get(
            "/stages/{id}/review",
            review_stage,
            doc("What publishing the stage would change, its conflicts, what is held back, and the fingerprint to publish it (`publish stages`). Writes nothing")
                .query(
                    "overwrite",
                    "A conflict to plan with Overwrite (`type:id`); repeatable. Every other conflict is skipped",
                )
                .query(
                    "cancel_on_conflict",
                    "`true` to plan publishing nothing if there is any conflict",
                ),
        )
        .post(
            "/stages/{id}/publish",
            publish_stage,
            doc("Publish the stage exactly as reviewed (`publish stages`; `X-CSRF-Token`). Body: `{fingerprint, overwrite: [..], cancel_on_conflict}`. 409 with the fresh `review` when the stage or Live changed since")
                .describe("Ask for the plan the review was asked for: the fingerprint covers the plan, so an `overwrite` or `cancel_on_conflict` that changes it does not match, while a key that names no conflict changes nothing."),
        )
        .post(
            "/stages/{id}/discard",
            discard_from_stage,
            doc("Remove one entry from the stage, never touching Live (`publish stages`; `X-CSRF-Token`). Body: `{entity}`, e.g. `item:<id>`, `url_alias:<id>`, `menu_link:<id>`, `deletion:item:<id>`. With `preview: true`, only says what would go"),
        )
}

/// One stage in the list.
#[derive(Debug, Serialize)]
struct StageSummary {
    id: Uuid,
    machine_name: String,
    label: String,
    is_live: bool,
    has_changes: bool,
}

/// A stage service error as an API answer.
fn answer_error(e: anyhow::Error) -> Response {
    if let Some(stale) = e.downcast_ref::<StaleReview>() {
        return (
            StatusCode::CONFLICT,
            Json(serde_json::json!({
                "error": "stale_review",
                "message": stale.to_string(),
                "review": stale.review,
            })),
        )
            .into_response();
    }
    match e.downcast_ref::<StageRequestError>() {
        Some(StageRequestError::NotFound(m)) => {
            AppError::with_status(StatusCode::NOT_FOUND, m.clone()).into_response()
        }
        Some(StageRequestError::Refused(m)) => AppError::bad_request(m.clone()).into_response(),
        None => AppError::internal_ctx(e, "stage request failed").into_response(),
    }
}

/// GET /api/v1/stages
async fn list_stages(State(state): State<AppState>, session: Session) -> Response {
    if let Err(refusal) =
        require_permission_json(&state, &session, crate::content::USE_STAGES).await
    {
        return refusal.into_response();
    }
    let stages = match state.stage().list_stages().await {
        Ok(stages) => stages,
        Err(e) => return answer_error(e),
    };
    let ids: Vec<Uuid> = stages.iter().map(|s| s.id).collect();
    let with_changes = match state.stage().stages_with_changes(&ids).await {
        Ok(with) => with,
        Err(e) => return answer_error(e),
    };
    let out: Vec<StageSummary> = stages
        .into_iter()
        .map(|stage| StageSummary {
            id: stage.id,
            is_live: stage.id == crate::models::stage::LIVE_STAGE_ID,
            has_changes: with_changes.contains(&stage.id),
            machine_name: stage.machine_name,
            label: stage.label,
        })
        .collect();
    Json(out).into_response()
}

/// The resolution query of a review: `overwrite` (repeatable) and
/// `cancel_on_conflict`.
fn review_query(raw: Option<&str>) -> (Vec<String>, bool) {
    let pairs: Vec<(String, String)> = raw
        .map(|q| {
            url::form_urlencoded::parse(q.as_bytes())
                .into_owned()
                .collect()
        })
        .unwrap_or_default();
    let overwrite = pairs
        .iter()
        .filter(|(k, _)| k == "overwrite")
        .map(|(_, v)| v.clone())
        .collect();
    let cancel = pairs
        .iter()
        .any(|(k, v)| k == "cancel_on_conflict" && (v == "true" || v == "1"));
    (overwrite, cancel)
}

/// GET /api/v1/stages/{id}/review
async fn review_stage(
    State(state): State<AppState>,
    session: Session,
    Path(id): Path<String>,
    RawQuery(query): RawQuery,
) -> Response {
    let user = match require_permission_json(&state, &session, PUBLISH_STAGES).await {
        Ok(user) => user,
        Err(refusal) => return refusal.into_response(),
    };
    let viewer = user_context_for(&state, &user).await;
    let stage = match state.stage().require_stage(&id).await {
        Ok(stage) => stage,
        Err(e) => return answer_error(e),
    };
    let (overwrite, cancel) = review_query(query.as_deref());
    match state
        .stage()
        .review(stage.id, &viewer, &resolution_from(&overwrite, cancel))
        .await
    {
        Ok(review) => Json(review).into_response(),
        Err(e) => answer_error(e),
    }
}

/// The publish request.
#[derive(Debug, Deserialize)]
struct PublishRequest {
    fingerprint: String,
    #[serde(default)]
    overwrite: Vec<String>,
    #[serde(default)]
    cancel_on_conflict: bool,
}

/// POST /api/v1/stages/{id}/publish
async fn publish_stage(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<PublishRequest>,
) -> Response {
    let user = match require_permission_json(&state, &session, PUBLISH_STAGES).await {
        Ok(user) => user,
        Err(refusal) => return refusal.into_response(),
    };
    if let Err(refusal) = require_csrf_header(&session, &headers).await {
        return refusal.into_response();
    }
    let actor = user_context_for(&state, &user).await;
    let stage = match state.stage().require_stage(&id).await {
        Ok(stage) => stage,
        Err(e) => return answer_error(e),
    };
    let resolution = resolution_from(&input.overwrite, input.cancel_on_conflict);
    match state
        .stage()
        .publish_reviewed(stage.id, &actor, &resolution, &input.fingerprint)
        .await
    {
        Ok(outcome) => Json(outcome).into_response(),
        Err(e) => answer_error(e),
    }
}

/// The discard request.
#[derive(Debug, Deserialize)]
struct DiscardRequest {
    entity: String,
    #[serde(default)]
    preview: bool,
}

/// POST /api/v1/stages/{id}/discard
async fn discard_from_stage(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(input): Json<DiscardRequest>,
) -> Response {
    let user = match require_permission_json(&state, &session, PUBLISH_STAGES).await {
        Ok(user) => user,
        Err(refusal) => return refusal.into_response(),
    };
    if let Err(refusal) = require_csrf_header(&session, &headers).await {
        return refusal.into_response();
    }
    let actor = user_context_for(&state, &user).await;
    let stage = match state.stage().require_stage(&id).await {
        Ok(stage) => stage,
        Err(e) => return answer_error(e),
    };
    if input.preview {
        return match state.stage().discard_preview(stage.id, &input.entity).await {
            Ok(preview) => Json(preview).into_response(),
            Err(e) => answer_error(e),
        };
    }
    match state.stage().discard(stage.id, &actor, &input.entity).await {
        Ok(outcome) => Json(outcome).into_response(),
        Err(e) => answer_error(e),
    }
}
