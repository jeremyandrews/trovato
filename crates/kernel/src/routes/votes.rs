//! The votes API: `PUT`, `DELETE` and `GET /api/v1/votes/{kind}/{target_type}/{target_id}`.
//!
//! The rules live in [`crate::votes::service`]; this maps them to JSON.

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use serde_json::Value;
use tower_sessions::Session;
use uuid::Uuid;

use super::helpers::{get_user_context, require_csrf_header, user_context_for};
use crate::error::AppError;
use crate::state::AppState;
use crate::votes::service::{self, Ballots, VoteError, body, write_body};

/// The routes.
pub fn api() -> super::api::ApiRoutes {
    use super::api::doc;
    let path = "/votes/{kind}/{target_type}/{target_id}";
    super::api::ApiRoutes::new("votes")
        .get(
            path,
            read_votes,
            doc("A target's aggregate, reaction counts and the caller's own vote (`view <kind> results`)"),
        )
        .put(
            path,
            cast_vote,
            doc("Cast or change the caller's vote: `{\"value\": 4}` or `{\"reaction\": \"love\"}` (`vote <kind>`; CSRF token)"),
        )
        .delete(
            path,
            retract_vote,
            doc("Retract the caller's vote (CSRF token)"),
        )
}

fn map(e: VoteError) -> AppError {
    match e {
        VoteError::NotFound(what) => AppError::with_status(StatusCode::NOT_FOUND, what),
        VoteError::Anonymous => AppError::unauthorized("Sign in to vote"),
        VoteError::Forbidden(why) => AppError::forbidden(why),
        VoteError::InsideTap => AppError::forbidden("A vote cannot be cast while one is reported"),
        VoteError::Invalid(why) => AppError::bad_request(why),
        VoteError::RateLimited(_) => {
            AppError::with_status(StatusCode::TOO_MANY_REQUESTS, "Too many votes; slow down")
        }
        VoteError::Internal(e) => AppError::internal(e),
    }
}

async fn read_votes(
    State(state): State<AppState>,
    session: Session,
    Path((kind, target_type, target_id)): Path<(String, String, Uuid)>,
) -> Result<Json<Value>, AppError> {
    let viewer = get_user_context(&session, &state).await;
    let (kind, tally, mine) = service::read(&state, &viewer, &kind, &target_type, target_id)
        .await
        .map_err(map)?;
    Ok(Json(body(
        &kind,
        &target_type,
        target_id,
        &tally,
        mine.as_ref(),
    )))
}

async fn cast_vote(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path((kind_name, target_type, target_id)): Path<(String, String, Uuid)>,
    Json(ballot): Json<Ballots>,
) -> Result<Json<Value>, AppError> {
    let user = super::helpers::require_login_json(&state, &session).await?;
    require_csrf_header(&session, &headers).await?;
    let ctx = user_context_for(&state, &user).await;
    let (kind, outcome) = service::cast(
        &state,
        &ctx,
        &kind_name,
        &target_type,
        target_id,
        ballot.value,
        ballot.reaction.as_deref(),
    )
    .await
    .map_err(map)?;
    Ok(Json(write_body(
        &ctx,
        &kind,
        &target_type,
        target_id,
        &outcome,
        outcome.current.as_ref(),
    )))
}

async fn retract_vote(
    State(state): State<AppState>,
    session: Session,
    headers: HeaderMap,
    Path((kind_name, target_type, target_id)): Path<(String, String, Uuid)>,
) -> Result<Json<Value>, AppError> {
    let user = super::helpers::require_login_json(&state, &session).await?;
    require_csrf_header(&session, &headers).await?;
    let ctx = user_context_for(&state, &user).await;
    let (kind, outcome) = service::retract(&state, &ctx, &kind_name, &target_type, target_id)
        .await
        .map_err(map)?;
    Ok(Json(write_body(
        &ctx,
        &kind,
        &target_type,
        target_id,
        &outcome,
        None,
    )))
}
