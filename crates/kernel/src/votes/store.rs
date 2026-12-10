//! The vote tables: cast, change and retract, with the aggregates kept exact in
//! the same transaction.
//!
//! One transaction per change takes an advisory lock for the (kind, target),
//! reads the user's previous vote, writes the new one, and applies the
//! difference to `vote_aggregate` and `vote_reaction_count` with upserts. The
//! lock serializes votes on one target, so the previous vote a change reads is
//! the one it replaces however many users vote at once; votes on other targets
//! never wait. `bayesian` is `(C * m + sum) / (C + count)`.

use std::collections::BTreeMap;

use anyhow::{Context as _, Result};
use serde::Serialize;
use sqlx::{PgPool, Postgres, Transaction};
use uuid::Uuid;

use super::kinds::VoteKind;

/// One user's vote.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct Ballot {
    /// Stars, -1 or +1, or 1 for a reaction.
    pub value: f64,
    /// The reaction key, for a reaction kind.
    pub reaction: Option<String>,
}

/// The aggregate of one target and kind.
#[derive(Debug, Clone, PartialEq, Serialize, sqlx::FromRow)]
pub struct Aggregate {
    /// Votes.
    pub count: i64,
    /// Sum of values.
    pub sum: f64,
    /// `sum / count`.
    pub average: f64,
    /// `(C * m + sum) / (C + count)`.
    pub bayesian: f64,
}

/// A target's aggregate and reaction counts.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Tally {
    /// `None` while the target has no votes of the kind.
    pub aggregate: Option<Aggregate>,
    /// Votes per reaction.
    pub reactions: BTreeMap<String, i64>,
}

/// What a write did.
#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    /// The user's vote before.
    pub previous: Option<Ballot>,
    /// The user's vote now.
    pub current: Option<Ballot>,
    /// The target's tally after.
    pub tally: Tally,
}

fn lock_key(kind: &str, target_type: &str, target_id: Uuid) -> String {
    format!("{kind}:{target_type}:{target_id}")
}

/// Cast or change `user`'s vote (`ballot` as [`VoteKind::check_ballot`] gave
/// it), or retract it (`None`).
pub async fn apply(
    pool: &PgPool,
    kind: &VoteKind,
    target_type: &str,
    target_id: Uuid,
    user_id: Uuid,
    ballot: Option<Ballot>,
) -> Result<Outcome> {
    let mut tx = pool.begin().await?;
    // Lock the parents first, in one order everywhere (kind, target, user, then
    // the target's votes), so a delete of any of them either waits for this
    // vote and then removes it, or finishes first and this vote is refused. The
    // kind is read from its row, not from the caller's copy, so the prior is
    // the one a concurrent save left.
    let stored: Option<(serde_json::Value,)> =
        sqlx::query_as("SELECT config FROM vote_kind WHERE name = $1 FOR SHARE")
            .bind(&kind.name)
            .fetch_optional(&mut *tx)
            .await?;
    let prior = stored
        .and_then(|(c,)| serde_json::from_value::<VoteKind>(c).ok())
        .ok_or(Gone("Vote kind not found"))?
        .prior();
    let parent = match target_type {
        "item" => "SELECT 1 FROM item WHERE id = $1 FOR KEY SHARE",
        "comment" => "SELECT 1 FROM comment WHERE id = $1 FOR KEY SHARE",
        _ => return Err(Gone("Target not found").into()),
    };
    if sqlx::query(parent)
        .bind(target_id)
        .fetch_optional(&mut *tx)
        .await?
        .is_none()
    {
        return Err(Gone("Target not found").into());
    }
    if ballot.is_some()
        && sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR KEY SHARE")
            .bind(user_id)
            .fetch_optional(&mut *tx)
            .await?
            .is_none()
    {
        return Err(Gone("User not found").into());
    }
    sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended($1, 0))")
        .bind(lock_key(&kind.name, target_type, target_id))
        .execute(&mut *tx)
        .await
        .context("failed to lock the target's votes")?;

    let previous: Option<Ballot> = sqlx::query_as(
        "SELECT value, reaction FROM vote \
         WHERE kind = $1 AND target_type = $2 AND target_id = $3 AND user_id = $4",
    )
    .bind(&kind.name)
    .bind(target_type)
    .bind(target_id)
    .bind(user_id)
    .fetch_optional(&mut *tx)
    .await?;

    match &ballot {
        Some(b) => {
            let now = chrono::Utc::now().timestamp();
            sqlx::query(
                "INSERT INTO vote (id, kind, target_type, target_id, user_id, value, reaction, \
                 created, changed) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8) \
                 ON CONFLICT (kind, target_type, target_id, user_id) DO UPDATE \
                 SET value = EXCLUDED.value, reaction = EXCLUDED.reaction, \
                 changed = EXCLUDED.changed",
            )
            .bind(Uuid::now_v7())
            .bind(&kind.name)
            .bind(target_type)
            .bind(target_id)
            .bind(user_id)
            .bind(b.value)
            .bind(&b.reaction)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        }
        None => {
            sqlx::query(
                "DELETE FROM vote WHERE kind = $1 AND target_type = $2 AND target_id = $3 \
                 AND user_id = $4",
            )
            .bind(&kind.name)
            .bind(target_type)
            .bind(target_id)
            .bind(user_id)
            .execute(&mut *tx)
            .await?;
        }
    }

    let delta_count = i64::from(ballot.is_some()) - i64::from(previous.is_some());
    let delta_sum =
        ballot.as_ref().map_or(0.0, |b| b.value) - previous.as_ref().map_or(0.0, |b| b.value);
    if delta_count != 0 || delta_sum != 0.0 {
        adjust_aggregate(
            &mut tx,
            prior,
            kind,
            target_type,
            target_id,
            delta_count,
            delta_sum,
        )
        .await?;
    }
    let old_reaction = previous.as_ref().and_then(|b| b.reaction.as_deref());
    let new_reaction = ballot.as_ref().and_then(|b| b.reaction.as_deref());
    if old_reaction != new_reaction {
        if let Some(r) = old_reaction {
            adjust_reaction(&mut tx, kind, target_type, target_id, r, -1).await?;
        }
        if let Some(r) = new_reaction {
            adjust_reaction(&mut tx, kind, target_type, target_id, r, 1).await?;
        }
    }

    let tally = tally_in(&mut tx, &kind.name, target_type, target_id).await?;
    tx.commit().await?;
    Ok(Outcome {
        previous,
        current: ballot,
        tally,
    })
}

async fn adjust_aggregate(
    tx: &mut Transaction<'_, Postgres>,
    prior: (f64, f64),
    kind: &VoteKind,
    target_type: &str,
    target_id: Uuid,
    delta_count: i64,
    delta_sum: f64,
) -> Result<()> {
    let (weight, mean) = prior;
    sqlx::query(
        "INSERT INTO vote_aggregate (kind, target_type, target_id, count, sum, average, bayesian) \
         VALUES ($1, $2, $3, $4, $5, 0, 0) \
         ON CONFLICT (kind, target_type, target_id) DO UPDATE \
         SET count = vote_aggregate.count + EXCLUDED.count, \
         sum = vote_aggregate.sum + EXCLUDED.sum",
    )
    .bind(&kind.name)
    .bind(target_type)
    .bind(target_id)
    .bind(delta_count)
    .bind(delta_sum)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "UPDATE vote_aggregate SET average = sum / count, \
         bayesian = ($4 * $5 + sum) / ($4 + count) \
         WHERE kind = $1 AND target_type = $2 AND target_id = $3 AND count > 0",
    )
    .bind(&kind.name)
    .bind(target_type)
    .bind(target_id)
    .bind(weight)
    .bind(mean)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "DELETE FROM vote_aggregate \
         WHERE kind = $1 AND target_type = $2 AND target_id = $3 AND count <= 0",
    )
    .bind(&kind.name)
    .bind(target_type)
    .bind(target_id)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn adjust_reaction(
    tx: &mut Transaction<'_, Postgres>,
    kind: &VoteKind,
    target_type: &str,
    target_id: Uuid,
    reaction: &str,
    delta: i64,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO vote_reaction_count (kind, target_type, target_id, reaction, count) \
         VALUES ($1, $2, $3, $4, $5) \
         ON CONFLICT (kind, target_type, target_id, reaction) DO UPDATE \
         SET count = vote_reaction_count.count + EXCLUDED.count",
    )
    .bind(&kind.name)
    .bind(target_type)
    .bind(target_id)
    .bind(reaction)
    .bind(delta)
    .execute(&mut **tx)
    .await?;
    sqlx::query(
        "DELETE FROM vote_reaction_count WHERE kind = $1 AND target_type = $2 \
         AND target_id = $3 AND reaction = $4 AND count <= 0",
    )
    .bind(&kind.name)
    .bind(target_type)
    .bind(target_id)
    .bind(reaction)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

async fn tally_in(
    tx: &mut Transaction<'_, Postgres>,
    kind: &str,
    target_type: &str,
    target_id: Uuid,
) -> Result<Tally> {
    let aggregate: Option<Aggregate> = sqlx::query_as(
        "SELECT count, sum, average, bayesian FROM vote_aggregate \
         WHERE kind = $1 AND target_type = $2 AND target_id = $3",
    )
    .bind(kind)
    .bind(target_type)
    .bind(target_id)
    .fetch_optional(&mut **tx)
    .await?;
    let reactions: Vec<(String, i64)> = sqlx::query_as(
        "SELECT reaction, count FROM vote_reaction_count \
         WHERE kind = $1 AND target_type = $2 AND target_id = $3",
    )
    .bind(kind)
    .bind(target_type)
    .bind(target_id)
    .fetch_all(&mut **tx)
    .await?;
    Ok(Tally {
        aggregate,
        reactions: reactions.into_iter().collect(),
    })
}

/// A target's aggregate and reaction counts.
pub async fn tally(pool: &PgPool, kind: &str, target_type: &str, target_id: Uuid) -> Result<Tally> {
    let mut tx = pool.begin().await?;
    let tally = tally_in(&mut tx, kind, target_type, target_id).await?;
    tx.commit().await?;
    Ok(tally)
}

/// `user`'s own vote.
pub async fn user_vote(
    pool: &PgPool,
    kind: &str,
    target_type: &str,
    target_id: Uuid,
    user_id: Uuid,
) -> Result<Option<Ballot>> {
    Ok(sqlx::query_as(
        "SELECT value, reaction FROM vote \
         WHERE kind = $1 AND target_type = $2 AND target_id = $3 AND user_id = $4",
    )
    .bind(kind)
    .bind(target_type)
    .bind(target_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?)
}

/// A target's tally and the viewer's own vote, from one snapshot.
pub async fn read(
    pool: &PgPool,
    kind: &str,
    target_type: &str,
    target_id: Uuid,
    viewer: Option<Uuid>,
) -> Result<(Tally, Option<Ballot>)> {
    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ")
        .execute(&mut *tx)
        .await?;
    let tally = tally_in(&mut tx, kind, target_type, target_id).await?;
    let mine = match viewer {
        Some(user) => {
            sqlx::query_as(
                "SELECT value, reaction FROM vote \
                 WHERE kind = $1 AND target_type = $2 AND target_id = $3 AND user_id = $4",
            )
            .bind(kind)
            .bind(target_type)
            .bind(target_id)
            .bind(user)
            .fetch_optional(&mut *tx)
            .await?
        }
        None => None,
    };
    tx.commit().await?;
    Ok((tally, mine))
}

/// A parent of a vote (the kind, the target or the voter) no longer exists.
#[derive(Debug)]
pub struct Gone(pub &'static str);

impl std::fmt::Display for Gone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Gone {}
