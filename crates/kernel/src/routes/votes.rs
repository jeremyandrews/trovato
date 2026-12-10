//! The votes API: `PUT`, `DELETE` and `GET /api/v1/votes/{kind}/{target_type}/{target_id}`.
//!
//! The rules live in [`crate::votes::service`]; this maps them to JSON.

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use serde::Deserialize;
use serde_json::{Value, json};
use tower_sessions::Session;
use uuid::Uuid;

use super::helpers::{get_user_context, require_csrf_header, user_context_for};
use crate::error::AppError;
use crate::state::AppState;
use crate::tap::UserContext;
use crate::votes::VoteKind;
use crate::votes::service::{self, VoteError};
use crate::votes::store::{Ballot, Outcome, Tally};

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

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Ballots {
    #[serde(default)]
    value: Option<f64>,
    #[serde(default)]
    reaction: Option<String>,
}

fn map(e: VoteError) -> AppError {
    match e {
        VoteError::NotFound(what) => AppError::with_status(StatusCode::NOT_FOUND, what),
        VoteError::Anonymous => AppError::unauthorized("Sign in to vote"),
        VoteError::Forbidden(why) => AppError::forbidden(why),
        VoteError::Invalid(why) => AppError::bad_request(why),
        VoteError::RateLimited(_) => {
            AppError::with_status(StatusCode::TOO_MANY_REQUESTS, "Too many votes; slow down")
        }
        VoteError::Internal(e) => AppError::internal(e),
    }
}

fn body(
    kind: &VoteKind,
    target_type: &str,
    target_id: Uuid,
    tally: &Tally,
    mine: Option<&Ballot>,
) -> Value {
    let reactions: Value = if kind.reactions.is_empty() {
        json!({})
    } else {
        kind.reactions
            .iter()
            .map(|r| {
                (
                    r.key.clone(),
                    json!(tally.reactions.get(&r.key).copied().unwrap_or(0)),
                )
            })
            .collect::<serde_json::Map<_, _>>()
            .into()
    };
    json!({
        "kind": kind.name,
        "target_type": target_type,
        "target_id": target_id,
        "aggregate": tally.aggregate,
        "reactions": reactions,
        "mine": mine,
    })
}

/// The answer to a write: the caller's own ballot always, the totals only to
/// a caller who may read this kind's results.
fn write_body(
    ctx: &UserContext,
    kind: &VoteKind,
    target_type: &str,
    target_id: Uuid,
    outcome: &Outcome,
    mine: Option<&Ballot>,
) -> Value {
    let tally = if ctx.can(&kind.results_permission()) {
        outcome.tally.clone()
    } else {
        Tally::default()
    };
    body(kind, target_type, target_id, &tally, mine)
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
