//! The rules a vote follows, shared by every way of casting one.
//!
//! In order: the kind exists and accepts the target's type; the voter is
//! signed in (anonymous voting is off) and holds `vote <kind>`; the voter is
//! within the per user rate limit; the target exists and the voter may view
//! it (a target they may not view is not found, so its existence does not
//! leak); the voter is not its author when the kind blocks that; the ballot
//! fits the kind. After the transaction commits the target's cache tags are
//! purged and `tap_vote` is dispatched.

use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use super::kinds::{self, ListVisibility, VoteKind};
use super::store::{self, Ballot, Outcome, Tally};
use crate::models::comment::CommentStatus;
use crate::state::AppState;
use crate::tap::{RequestState, UserContext};

/// The rate limit category and its allowance: casts, changes and retracts per
/// user per minute.
const RATE_CATEGORY: &str = "vote";
const RATE_LIMIT: u32 = 60;

tokio::task_local! {
    /// Set while `tap_vote` is dispatched. A handler that voted would be told of
    /// its own vote, without end, so a vote made there is refused.
    static TELLING: ();
}

/// Whether this call is made from inside a `tap_vote` handler.
fn inside_tap() -> bool {
    TELLING.try_with(|()| ()).is_ok()
}

/// Run a future as though `tap_vote` were being dispatched around it: the hook
/// for testing the guard without a fixture plugin that votes from its handler.
#[doc(hidden)]
pub async fn telling_for_test<F: std::future::Future>(f: F) -> F::Output {
    TELLING.scope((), f).await
}

/// Why a vote was refused.
#[derive(Debug)]
pub enum VoteError {
    /// No such kind, target, or a target the viewer may not see.
    NotFound(&'static str),
    /// Not signed in.
    Anonymous,
    /// Refused: the reason.
    Forbidden(String),
    /// Made from inside a `tap_vote` handler.
    InsideTap,
    /// The ballot or the target type does not fit the kind.
    Invalid(String),
    /// Too many votes; seconds to wait.
    RateLimited(u64),
    /// A failure on the server.
    Internal(anyhow::Error),
}

impl From<anyhow::Error> for VoteError {
    fn from(e: anyhow::Error) -> Self {
        Self::Internal(e)
    }
}

/// A resolved target.
#[derive(Debug, Clone)]
pub struct Target {
    /// `item` or `comment`.
    pub target_type: &'static str,
    /// Its id.
    pub id: Uuid,
    /// The item type (for a comment, of the item it is on).
    pub item_type: String,
    /// Who wrote it.
    pub author_id: Uuid,
    /// The item whose pages show it.
    pub item_id: Uuid,
}

/// The target of `target_type` named `id`, if `viewer` may view it.
pub async fn resolve_target(
    state: &AppState,
    viewer: &UserContext,
    target_type: &str,
    id: Uuid,
) -> Result<Target, VoteError> {
    let not_found = VoteError::NotFound("Target not found");
    match target_type {
        "item" => {
            let item = state
                .items()
                .load_shown(id)
                .await?
                .ok_or(VoteError::NotFound("Target not found"))?;
            if !state.items().check_access(&item, "view", viewer).await? {
                return Err(not_found);
            }
            Ok(Target {
                target_type: "item",
                id,
                item_type: item.item_type.clone(),
                author_id: item.author_id,
                item_id: id,
            })
        }
        "comment" => {
            let comments = state
                .comments_if_enabled()
                .ok_or(VoteError::NotFound("Target not found"))?;
            let comment = comments
                .load(id)
                .await?
                .ok_or(VoteError::NotFound("Target not found"))?;
            let item = state
                .items()
                .load(comment.item_id)
                .await?
                .ok_or(VoteError::NotFound("Target not found"))?;
            if !state.items().check_access(&item, "view", viewer).await? {
                return Err(not_found);
            }
            if comment.status != CommentStatus::Published.as_i16() {
                let is_author = viewer.is_author(comment.author_id);
                if !is_author && !viewer.can("administer comments") {
                    return Err(not_found);
                }
            }
            Ok(Target {
                target_type: "comment",
                id,
                item_type: item.item_type.clone(),
                author_id: comment.author_id,
                item_id: comment.item_id,
            })
        }
        _ => Err(VoteError::NotFound("Target not found")),
    }
}

fn kind_for(name: &str) -> Result<Arc<VoteKind>, VoteError> {
    kinds::get(name).ok_or(VoteError::NotFound("Vote kind not found"))
}

/// Cast or change `voter`'s vote on a target.
pub async fn cast(
    state: &AppState,
    voter: &UserContext,
    kind_name: &str,
    target_type: &str,
    target_id: Uuid,
    value: Option<f64>,
    reaction: Option<&str>,
) -> Result<(Arc<VoteKind>, Outcome), VoteError> {
    if inside_tap() {
        return Err(VoteError::InsideTap);
    }
    let kind = kind_for(kind_name)?;
    if !voter.authenticated {
        return Err(VoteError::Anonymous);
    }
    if !voter.can(&kind.vote_permission()) {
        return Err(VoteError::Forbidden(format!(
            "Permission required: {}",
            kind.vote_permission()
        )));
    }
    limit(state, voter.id).await?;
    let target = resolve_target(state, voter, target_type, target_id).await?;
    if !kind.accepts(target.target_type, &target.item_type) {
        return Err(VoteError::Invalid(format!(
            "{} does not accept votes on this {}",
            kind.name, target.target_type
        )));
    }
    if kind.block_author && target.author_id == voter.id {
        return Err(VoteError::Forbidden(
            "You cannot vote on your own content".into(),
        ));
    }
    let (value, reaction) = kind
        .check_ballot(value, reaction)
        .map_err(VoteError::Invalid)?;
    let outcome = store::apply(
        state.db(),
        &kind,
        target.target_type,
        target.id,
        voter.id,
        Some(Ballot { value, reaction }),
    )
    .await
    .map_err(applied)?;
    // Casting what the voter already cast changes nothing: no purge, no tap.
    if outcome.previous != outcome.current {
        after_commit(state, &kind, &target, voter.id, &outcome).await;
    }
    Ok((kind, outcome))
}

/// Retract `voter`'s vote on a target. Needs only that the voter may view it.
pub async fn retract(
    state: &AppState,
    voter: &UserContext,
    kind_name: &str,
    target_type: &str,
    target_id: Uuid,
) -> Result<(Arc<VoteKind>, Outcome), VoteError> {
    if inside_tap() {
        return Err(VoteError::InsideTap);
    }
    let kind = kind_for(kind_name)?;
    if !voter.authenticated {
        return Err(VoteError::Anonymous);
    }
    limit(state, voter.id).await?;
    let target = resolve_target(state, voter, target_type, target_id).await?;
    if !kind.accepts(target.target_type, &target.item_type) {
        return Err(VoteError::Invalid(format!(
            "{} does not accept votes on this {}",
            kind.name, target.target_type
        )));
    }
    let outcome = store::apply(
        state.db(),
        &kind,
        target.target_type,
        target.id,
        voter.id,
        None,
    )
    .await
    .map_err(applied)?;
    if outcome.previous.is_some() {
        after_commit(state, &kind, &target, voter.id, &outcome).await;
    }
    Ok((kind, outcome))
}

/// What a viewer sees of a target's votes: the tally (with `view <kind>
/// results`) and their own vote. Never another user's.
pub async fn read(
    state: &AppState,
    viewer: &UserContext,
    kind_name: &str,
    target_type: &str,
    target_id: Uuid,
) -> Result<(Arc<VoteKind>, Tally, Option<Ballot>), VoteError> {
    let kind = kind_for(kind_name)?;
    if !viewer.can(&kind.results_permission()) {
        return Err(VoteError::Forbidden(format!(
            "Permission required: {}",
            kind.results_permission()
        )));
    }
    let target = resolve_target(state, viewer, target_type, target_id).await?;
    if !kind.accepts(target.target_type, &target.item_type) {
        return Err(VoteError::Invalid(format!(
            "{} does not accept votes on this {}",
            kind.name, target.target_type
        )));
    }
    let (tally, mine) = store::read(
        state.db(),
        &kind.name,
        target.target_type,
        target.id,
        viewer.authenticated.then_some(viewer.id),
    )
    .await?;
    Ok((kind, tally, mine))
}

/// A vote whose kind, target or voter was deleted meanwhile is refused as not
/// found.
fn applied(e: anyhow::Error) -> VoteError {
    match e.downcast_ref::<store::Gone>() {
        Some(store::Gone(what)) => VoteError::NotFound(what),
        None => VoteError::Internal(e),
    }
}

async fn limit(state: &AppState, user: Uuid) -> Result<(), VoteError> {
    state
        .rate_limiter()
        .check_limit(
            RATE_CATEGORY,
            &user.to_string(),
            RATE_LIMIT,
            Duration::from_secs(60),
        )
        .await
        .map_err(VoteError::RateLimited)
}

/// Purge the target's cache tags and dispatch `tap_vote`.
async fn after_commit(
    state: &AppState,
    kind: &VoteKind,
    target: &Target,
    user_id: Uuid,
    outcome: &Outcome,
) {
    crate::edge_cache::purge([
        crate::edge_cache::tags::item_tag(target.item_id),
        crate::edge_cache::tags::ITEMS.to_string(),
    ]);
    let payload = event_payload(kind, target, user_id, outcome);
    let request = RequestState::new(
        crate::services::system_account::context_or_unloaded(state.db()).await,
        state.tap_services().clone(),
    );
    TELLING
        .scope(
            (),
            state
                .tap_dispatcher()
                .dispatch("tap_vote", &payload.to_string(), request),
        )
        .await;
}

/// What a caller casts: `{"value": 4}` or `{"reaction": "love"}`.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ballots {
    #[serde(default)]
    pub value: Option<f64>,
    #[serde(default)]
    pub reaction: Option<String>,
}

/// A target's votes as every caller reads them: the REST routes and the `vote`
/// host interface.
pub fn body(
    kind: &VoteKind,
    target_type: &str,
    target_id: Uuid,
    tally: &Tally,
    mine: Option<&Ballot>,
) -> serde_json::Value {
    let reactions: serde_json::Value = if kind.reactions.is_empty() {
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
pub fn write_body(
    ctx: &UserContext,
    kind: &VoteKind,
    target_type: &str,
    target_id: Uuid,
    outcome: &Outcome,
    mine: Option<&Ballot>,
) -> serde_json::Value {
    let tally = if ctx.can(&kind.results_permission()) {
        outcome.tally.clone()
    } else {
        Tally::default()
    };
    body(kind, target_type, target_id, &tally, mine)
}

/// What `tap_vote` receives: the event (`cast`, `change` or `retract`), the
/// vote before and after, and the target's new aggregate and reaction counts.
pub fn event_payload(
    kind: &VoteKind,
    target: &Target,
    user_id: Uuid,
    outcome: &Outcome,
) -> serde_json::Value {
    let event = match (&outcome.previous, &outcome.current) {
        (None, Some(_)) => "cast",
        (Some(_), Some(_)) => "change",
        _ => "retract",
    };
    let mut payload = json!({
        "event": event,
        "kind": kind.name,
        "target_type": target.target_type,
        "target_id": target.id,
        "item_id": target.item_id,
        "aggregate": outcome.tally.aggregate,
        "reactions": outcome.tally.reactions,
    });
    // Who voted what is only for a kind whose votes are public; a subscriber
    // to a private kind learns the new totals, not the voter or the ballot.
    if kind.list_visibility == ListVisibility::Public {
        payload["user_id"] = json!(user_id);
        payload["value"] = json!(outcome.current.as_ref().map(|b| b.value));
        payload["reaction"] = json!(outcome.current.as_ref().and_then(|b| b.reaction.clone()));
        payload["previous_value"] = json!(outcome.previous.as_ref().map(|b| b.value));
        payload["previous_reaction"] =
            json!(outcome.previous.as_ref().and_then(|b| b.reaction.clone()));
    }
    payload
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn the_tap_payload_names_the_event_and_the_new_aggregate() {
        let kind: VoteKind = serde_json::from_value(serde_json::json!({
            "name": "rating", "label": "Rating", "type": "stars", "item_types": ["page"]
        }))
        .unwrap();
        let target = Target {
            target_type: "item",
            id: Uuid::nil(),
            item_type: "page".into(),
            author_id: Uuid::nil(),
            item_id: Uuid::nil(),
        };
        let aggregate = store::Aggregate {
            count: 1,
            sum: 4.0,
            average: 4.0,
            bayesian: 3.1666666666666665,
        };
        let mut outcome = Outcome {
            previous: None,
            current: Some(Ballot {
                value: 4.0,
                reaction: None,
            }),
            tally: Tally {
                aggregate: Some(aggregate),
                reactions: Default::default(),
            },
        };
        let p = event_payload(&kind, &target, Uuid::nil(), &outcome);
        assert_eq!(p["event"], "cast");
        assert!(p.get("value").is_none() && p.get("user_id").is_none());
        let mut public = kind.clone();
        public.list_visibility = ListVisibility::Public;
        let p = event_payload(&public, &target, Uuid::nil(), &outcome);
        assert_eq!(p["value"], 4.0);
        assert_eq!(p["aggregate"]["count"], 1);
        outcome.previous = outcome.current.clone();
        assert_eq!(
            event_payload(&kind, &target, Uuid::nil(), &outcome)["event"],
            "change"
        );
        outcome.current = None;
        outcome.tally.aggregate = None;
        let p = event_payload(&public, &target, Uuid::nil(), &outcome);
        assert_eq!(p["event"], "retract");
        assert_eq!(p["previous_value"], 4.0);
        assert!(p["aggregate"].is_null());
    }
}
