//! Vote kinds: the configuration entity `vote_kind.<name>`, its validation,
//! the Bayesian average, and the registry every vote route reads.
//!
//! The registry is loaded at startup and reloaded on every server when a kind
//! changes, through the `VoteKinds` cache generation. Loading it also
//! registers `vote`, `vote_aggregate` and `vote_reaction_count` as tables a
//! gather may join, the `vote` scope reading which kinds are public from `vote_kind`.

use std::collections::BTreeMap;
use std::sync::{Arc, LazyLock, RwLock};

use anyhow::{Context as _, Result};
use sea_query::{Alias, Expr, Query};
use serde::{Deserialize, Serialize};
use sqlx::PgPool;

use crate::cache::reload::ReloadOrder;
use crate::gather::{JoinableTable, RowScope, register_joinable_table};

/// The default maximum of a `stars` kind.
pub const DEFAULT_STARS_MAX: u32 = 5;
/// The default prior weight `C`, in votes.
pub const DEFAULT_PRIOR_WEIGHT: f64 = 5.0;
/// The lowest whole star value.
pub const STARS_MIN: f64 = 1.0;
/// The lowest half star value.
pub const HALF_STARS_MIN: f64 = 0.5;
/// The most reactions one reaction kind may have.
pub const MAX_REACTIONS: usize = 24;

/// What a kind's value means.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum KindType {
    /// A rating from 1 to `max` (half steps when `half_stars`).
    Stars,
    /// -1 or +1.
    UpDown,
    /// One key of an ordered set; each vote counts 1.
    Reaction,
}

/// Who may see the list of voters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ListVisibility {
    /// A user sees only their own votes.
    #[default]
    #[serde(rename = "self")]
    SelfOnly,
    /// Anyone who may view the target sees every vote.
    Public,
}

impl ListVisibility {
    fn is_default(&self) -> bool {
        *self == Self::SelfOnly
    }
}

/// One reaction of a `reaction` kind.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reaction {
    /// The key a vote stores.
    pub key: String,
    /// The label shown.
    pub label: String,
}

/// A vote kind, as `vote_kind.<name>.yml` holds it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VoteKind {
    /// Machine name.
    pub name: String,
    /// Label.
    pub label: String,
    /// `stars`, `updown` or `reaction`.
    #[serde(rename = "type")]
    pub kind_type: KindType,
    /// Item types whose items accept this kind.
    #[serde(default)]
    pub item_types: Vec<String>,
    /// Item types whose comments accept this kind. Comments carry no type of
    /// their own: a comment has the type of the item it is on.
    #[serde(default)]
    pub comment_types: Vec<String>,
    /// Who sees the voters.
    #[serde(default, skip_serializing_if = "ListVisibility::is_default")]
    pub list_visibility: ListVisibility,
    /// Whether the author of a target is refused a vote on it (default on).
    #[serde(default = "yes")]
    pub block_author: bool,
    /// `stars`: the maximum (default 5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max: Option<u32>,
    /// `stars`: whether half steps are allowed.
    #[serde(default, skip_serializing_if = "is_false")]
    pub half_stars: bool,
    /// `reaction`: the ordered set (default `like` .. `angry`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<Reaction>,
    /// `stars`: the Bayesian prior weight `C`, in votes (default 5).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_weight: Option<f64>,
    /// `stars`: the Bayesian prior mean `m` (default the scale midpoint).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prior_mean: Option<f64>,
}

fn yes() -> bool {
    true
}

fn is_false(b: &bool) -> bool {
    !*b
}

/// The default reaction set.
pub fn default_reactions() -> Vec<Reaction> {
    [
        ("like", "Like"),
        ("love", "Love"),
        ("laugh", "Laugh"),
        ("wow", "Wow"),
        ("sad", "Sad"),
        ("angry", "Angry"),
    ]
    .into_iter()
    .map(|(key, label)| Reaction {
        key: key.into(),
        label: label.into(),
    })
    .collect()
}

/// The Bayesian average `(C * m + sum) / (C + count)`.
pub fn bayesian(weight: f64, mean: f64, sum: f64, count: i64) -> f64 {
    (weight * mean + sum) / (weight + count as f64)
}

fn is_machine_name(s: &str) -> bool {
    let mut chars = s.chars();
    chars.next().is_some_and(|c| c.is_ascii_lowercase())
        && s.len() <= 64
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

impl VoteKind {
    /// The kind with every default filled in, or every problem at once.
    pub fn normalized(mut self) -> Result<Self, Vec<String>> {
        let mut errors = Vec::new();
        if !is_machine_name(&self.name) {
            errors.push(format!(
                "'{}' is not a machine name (lowercase letters, digits, underscores)",
                self.name
            ));
        }
        if self.label.trim().is_empty() {
            errors.push("label is empty".to_string());
        }
        let stars_only = [
            (self.max.is_some(), "max"),
            (self.half_stars, "half_stars"),
            (self.prior_weight.is_some(), "prior_weight"),
            (self.prior_mean.is_some(), "prior_mean"),
        ];
        match self.kind_type {
            KindType::Stars => {
                let max = *self.max.get_or_insert(DEFAULT_STARS_MAX);
                if !(2..=10).contains(&max) {
                    errors.push(format!("max {max} is outside 2 to 10"));
                }
                let weight = *self.prior_weight.get_or_insert(DEFAULT_PRIOR_WEIGHT);
                if !weight.is_finite() || weight < 0.0 {
                    errors.push("prior_weight must be zero or more".to_string());
                }
                let low = self.lowest();
                let mean = *self.prior_mean.get_or_insert((low + f64::from(max)) / 2.0);
                if !mean.is_finite() || mean < low || mean > f64::from(max) {
                    errors.push(format!("prior_mean {mean} is outside {low} to {max}"));
                }
                if !self.reactions.is_empty() {
                    errors.push("reactions belong to a reaction kind".to_string());
                }
            }
            KindType::UpDown | KindType::Reaction => {
                for (set, what) in stars_only {
                    if set {
                        errors.push(format!("{what} belongs to a stars kind"));
                    }
                }
                if self.kind_type == KindType::UpDown && !self.reactions.is_empty() {
                    errors.push("reactions belong to a reaction kind".to_string());
                }
            }
        }
        if self.kind_type == KindType::Reaction {
            if self.reactions.is_empty() {
                self.reactions = default_reactions();
            }
            if self.reactions.len() > MAX_REACTIONS {
                errors.push(format!("a kind has at most {MAX_REACTIONS} reactions"));
            }
            let mut seen = std::collections::HashSet::new();
            for r in &self.reactions {
                if !is_machine_name(&r.key) {
                    errors.push(format!("reaction key '{}' is not a machine name", r.key));
                }
                if r.label.trim().is_empty() {
                    errors.push(format!("reaction '{}' has no label", r.key));
                }
                if !seen.insert(r.key.clone()) {
                    errors.push(format!("reaction '{}' is listed twice", r.key));
                }
            }
        }
        if self.item_types.is_empty() && self.comment_types.is_empty() {
            errors.push("a kind must accept at least one item type or comment type".to_string());
        }
        if errors.is_empty() {
            Ok(self)
        } else {
            Err(errors)
        }
    }

    /// The lowest value a `stars` ballot may take.
    pub fn lowest(&self) -> f64 {
        if self.half_stars {
            HALF_STARS_MIN
        } else {
            STARS_MIN
        }
    }

    /// The permission to cast this kind.
    pub fn vote_permission(&self) -> String {
        format!("vote {}", self.name)
    }

    /// The permission to read this kind's aggregates.
    pub fn results_permission(&self) -> String {
        format!("view {} results", self.name)
    }

    /// Whether this kind accepts votes on a target of `target_type` whose
    /// item type is `item_type`.
    pub fn accepts(&self, target_type: &str, item_type: &str) -> bool {
        let list = match target_type {
            "item" => &self.item_types,
            "comment" => &self.comment_types,
            _ => return false,
        };
        list.iter().any(|t| t == item_type)
    }

    /// The Bayesian prior `(C, m)`: zero weight for a kind that is not stars,
    /// so its `bayesian` is its average.
    pub fn prior(&self) -> (f64, f64) {
        match self.kind_type {
            KindType::Stars => (
                self.prior_weight.unwrap_or(DEFAULT_PRIOR_WEIGHT),
                self.prior_mean.unwrap_or(
                    (self.lowest() + f64::from(self.max.unwrap_or(DEFAULT_STARS_MAX))) / 2.0,
                ),
            ),
            _ => (0.0, 0.0),
        }
    }

    /// Check a submitted value or reaction and give the stored pair
    /// `(value, reaction)`.
    pub fn check_ballot(
        &self,
        value: Option<f64>,
        reaction: Option<&str>,
    ) -> Result<(f64, Option<String>), String> {
        match self.kind_type {
            KindType::Stars => {
                if reaction.is_some() {
                    return Err("a stars kind takes a value, not a reaction".into());
                }
                let v = value.ok_or("value is required")?;
                let max = f64::from(self.max.unwrap_or(DEFAULT_STARS_MAX));
                let step = if self.half_stars { 0.5 } else { 1.0 };
                let low = self.lowest();
                if !v.is_finite() || v < low || v > max || (v / step).fract() != 0.0 {
                    return Err(format!("value must be {low} to {max} in steps of {step}"));
                }
                Ok((v, None))
            }
            KindType::UpDown => {
                if reaction.is_some() {
                    return Err("an updown kind takes a value, not a reaction".into());
                }
                match value {
                    Some(v) if v == 1.0 || v == -1.0 => Ok((v, None)),
                    _ => Err("value must be -1 or 1".into()),
                }
            }
            KindType::Reaction => {
                if value.is_some() {
                    return Err("a reaction kind takes a reaction, not a value".into());
                }
                let key = reaction.ok_or("reaction is required")?;
                if !self.reactions.iter().any(|r| r.key == key) {
                    return Err(format!("'{key}' is not a reaction of this kind"));
                }
                Ok((1.0, Some(key.to_string())))
            }
        }
    }
}

type Registry = BTreeMap<String, Arc<VoteKind>>;

static REGISTRY: LazyLock<RwLock<Arc<Registry>>> =
    LazyLock::new(|| RwLock::new(Arc::new(Registry::new())));

fn snapshot() -> Arc<Registry> {
    REGISTRY.read().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The kind named `name`.
pub fn get(name: &str) -> Option<Arc<VoteKind>> {
    snapshot().get(name).cloned()
}

/// Every kind, by name.
pub fn all() -> Vec<Arc<VoteKind>> {
    snapshot().values().cloned().collect()
}

/// Every permission the kinds generate, with a description, for the grid and
/// for config import validation.
pub fn permissions() -> Vec<(String, String)> {
    all()
        .iter()
        .flat_map(|k| {
            [
                (k.vote_permission(), format!("Cast {} votes.", k.label)),
                (
                    k.results_permission(),
                    format!("See the {} results.", k.label),
                ),
            ]
        })
        .collect()
}

/// A stored row as this release reads it; `None`, with an error naming it,
/// when it no longer parses.
fn parse(name: String, config: serde_json::Value) -> Option<VoteKind> {
    match serde_json::from_value::<VoteKind>(config) {
        Ok(kind) if kind.name == name => Some(kind),
        Ok(_) => {
            tracing::error!(kind = %name, "stored vote kind names another kind; disabled");
            None
        }
        Err(e) => {
            tracing::error!(kind = %name, error = %e, "stored vote kind does not parse; disabled");
            None
        }
    }
}

/// Every stored kind.
pub async fn list(pool: &PgPool) -> Result<Vec<VoteKind>> {
    let rows: Vec<(String, serde_json::Value)> =
        sqlx::query_as("SELECT name, config FROM vote_kind ORDER BY name")
            .fetch_all(pool)
            .await
            .context("failed to list vote kinds")?;
    Ok(rows.into_iter().filter_map(|(n, c)| parse(n, c)).collect())
}

/// One stored kind.
pub async fn find(pool: &PgPool, name: &str) -> Result<Option<VoteKind>> {
    let row: Option<(String, serde_json::Value)> =
        sqlx::query_as("SELECT name, config FROM vote_kind WHERE name = $1")
            .bind(name)
            .fetch_optional(pool)
            .await
            .context("failed to read the vote kind")?;
    Ok(row.and_then(|(n, c)| parse(n, c)))
}

/// Load the stored kinds into the registry and refresh the gather tables.
/// Of two reloads at once the one begun last wins.
pub async fn reload(pool: &PgPool) -> Result<()> {
    static ORDER: ReloadOrder = ReloadOrder::new();
    let read = async {
        let kinds = list(pool).await?.into_iter();
        Ok::<Arc<Registry>, anyhow::Error>(Arc::new(
            kinds.map(|k| (k.name.clone(), Arc::new(k))).collect(),
        ))
    };
    ORDER
        .run(read, |kinds| {
            std::mem::replace(
                &mut *REGISTRY.write().unwrap_or_else(|e| e.into_inner()),
                kinds,
            )
        })
        .await?;
    register_gather_tables();
    Ok(())
}

/// The names of the kinds whose votes anyone may read.
fn public_kind_names() -> sea_query::SelectStatement {
    Query::select()
        .column(Alias::new("name"))
        .from(Alias::new("vote_kind"))
        .and_where(Expr::cust("config->>'list_visibility' = 'public'"))
        .to_owned()
}

/// Register the vote tables as joinable. `vote` is scoped to the viewer's own
/// rows plus those of the kinds that are public, read from `vote_kind` each
/// time a gather runs, so a kind made private stops being readable at once on
/// every server.
pub fn register_gather_tables() {
    let tables = [
        JoinableTable {
            table: "vote_aggregate".into(),
            unique_keys: vec![vec![
                "kind".into(),
                "target_type".into(),
                "target_id".into(),
            ]],
            ..Default::default()
        },
        JoinableTable {
            table: "vote_reaction_count".into(),
            unique_keys: vec![vec![
                "kind".into(),
                "target_type".into(),
                "target_id".into(),
                "reaction".into(),
            ]],
            ..Default::default()
        },
        JoinableTable {
            table: "vote".into(),
            unique_keys: vec![vec![
                "kind".into(),
                "target_type".into(),
                "target_id".into(),
                "user_id".into(),
            ]],
            row_scope: Some(RowScope::Any(vec![
                RowScope::OwnerIsViewer {
                    column: "user_id".into(),
                },
                RowScope::ColumnInSubquery {
                    column: "kind".into(),
                    query: public_kind_names,
                },
            ])),
            ..Default::default()
        },
    ];
    for table in tables {
        let name = table.table.clone();
        if let Err(e) = register_joinable_table(table) {
            tracing::error!(table = %name, error = %e, "failed to register a vote table for gathers");
        }
    }
}

/// Save a kind (already [normalized](VoteKind::normalized)) and make every
/// server read it.
///
/// The stored row is locked while it is checked and written, so a vote cast
/// meanwhile (which holds the row shared) either commits first and is covered
/// by the check and the rewrite, or waits and reads the new configuration.
pub async fn save(pool: &PgPool, kind: &VoteKind) -> Result<()> {
    let mut tx = pool.begin().await?;
    let stored: Option<(serde_json::Value,)> =
        sqlx::query_as("SELECT config FROM vote_kind WHERE name = $1 FOR UPDATE")
            .bind(&kind.name)
            .fetch_optional(&mut *tx)
            .await
            .context("failed to read the vote kind")?;
    let existing = stored.and_then(|(c,)| parse(kind.name.clone(), c));
    if let Some(existing) = &existing {
        // Votes cast under one type mean nothing under another.
        if existing.kind_type != kind.kind_type {
            let has_votes: bool =
                sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM vote WHERE kind = $1)")
                    .bind(&kind.name)
                    .fetch_one(&mut *tx)
                    .await?;
            if has_votes {
                anyhow::bail!(
                    "vote_kind.{} has votes, so its type cannot change; delete the kind first",
                    kind.name
                );
            }
        }
        // A reaction in use cannot be dropped: its votes would still count in
        // the totals but show under no reaction.
        if kind.kind_type == KindType::Reaction {
            let keys: Vec<String> = kind.reactions.iter().map(|r| r.key.clone()).collect();
            let in_use: Option<String> = sqlx::query_scalar(
                "SELECT reaction FROM vote_reaction_count \
                 WHERE kind = $1 AND reaction <> ALL($2) LIMIT 1",
            )
            .bind(&kind.name)
            .bind(&keys)
            .fetch_optional(&mut *tx)
            .await?;
            if let Some(key) = in_use {
                anyhow::bail!(
                    "vote_kind.{} has votes for reaction '{key}', so it cannot be removed",
                    kind.name
                );
            }
        }
    }
    let now = chrono::Utc::now().timestamp();
    sqlx::query(
        "INSERT INTO vote_kind (name, config, changed) VALUES ($1, $2, $3) \
         ON CONFLICT (name) DO UPDATE SET config = EXCLUDED.config, \
         changed = GREATEST(EXCLUDED.changed, vote_kind.changed + 1)",
    )
    .bind(&kind.name)
    .bind(serde_json::to_value(kind).context("failed to serialise the vote kind")?)
    .bind(now)
    .execute(&mut *tx)
    .await
    .context("failed to save the vote kind")?;
    // A changed prior moves every stored Bayesian average; an edit that leaves
    // it alone touches no aggregate.
    let (weight, mean) = kind.prior();
    if existing.is_some_and(|e| e.prior() != (weight, mean)) {
        sqlx::query(
            "UPDATE vote_aggregate SET bayesian = ($2 * $3 + sum) / ($2 + count) \
             WHERE kind = $1",
        )
        .bind(&kind.name)
        .bind(weight)
        .bind(mean)
        .execute(&mut *tx)
        .await
        .context("failed to recompute the Bayesian averages")?;
    }
    tx.commit().await?;
    changed(pool).await;
    Ok(())
}

/// Delete a kind and its votes. Whether there was one.
pub async fn delete(pool: &PgPool, name: &str) -> Result<bool> {
    let mut tx = pool.begin().await?;
    let done = sqlx::query("DELETE FROM vote_kind WHERE name = $1")
        .bind(name)
        .execute(&mut *tx)
        .await
        .context("failed to delete the vote kind")?
        .rows_affected()
        > 0;
    sqlx::query("DELETE FROM vote WHERE kind = $1")
        .bind(name)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM vote_aggregate WHERE kind = $1")
        .bind(name)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM vote_reaction_count WHERE kind = $1")
        .bind(name)
        .execute(&mut *tx)
        .await?;
    // As a deleted text format's: a grant left under the name would come to
    // whatever has the name next.
    if done {
        sqlx::query("DELETE FROM role_permissions WHERE permission = ANY($1)")
            .bind([format!("vote {name}"), format!("view {name} results")])
            .execute(&mut *tx)
            .await
            .context("failed to revoke the deleted vote kind's permissions")?;
    }
    tx.commit().await?;
    if done {
        changed(pool).await;
    }
    Ok(done)
}

async fn changed(pool: &PgPool) {
    if let Err(e) = reload(pool).await {
        tracing::warn!(error = %e, "failed to reload vote kinds after a change");
    }
    crate::cache::generation::bump(crate::cache::generation::CacheKind::VoteKinds);
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn stars() -> VoteKind {
        serde_json::from_value(serde_json::json!({
            "name": "rating", "label": "Rating", "type": "stars", "item_types": ["page"]
        }))
        .unwrap()
    }

    #[test]
    fn no_votes_gives_the_prior_mean() {
        // sum 0, count 0: (5 * 3 + 0) / (5 + 0) = 3.
        assert_eq!(bayesian(5.0, 3.0, 0.0, 0), 3.0);
    }

    #[test]
    fn hand_computed_values() {
        // C 5, m 3, two votes of 5: (15 + 10) / 7.
        assert!((bayesian(5.0, 3.0, 10.0, 2) - 25.0 / 7.0).abs() < 1e-12);
        // One vote of 1: (15 + 1) / 6.
        assert!((bayesian(5.0, 3.0, 1.0, 1) - 16.0 / 6.0).abs() < 1e-12);
    }

    #[test]
    fn many_votes_approach_the_mean_of_the_votes() {
        // 100000 votes averaging 4.5: within 0.001 of 4.5.
        let b = bayesian(5.0, 3.0, 4.5 * 100_000.0, 100_000);
        assert!((b - 4.5).abs() < 0.001, "{b}");
    }

    #[test]
    fn defaults_are_filled_in() {
        let k = stars().normalized().unwrap();
        assert_eq!(k.max, Some(5));
        assert_eq!(k.prior_weight, Some(5.0));
        assert_eq!(k.prior_mean, Some(3.0));
        assert!(k.block_author);
        assert_eq!(k.list_visibility, ListVisibility::SelfOnly);
        let r: VoteKind = serde_json::from_value(serde_json::json!({
            "name": "react", "label": "React", "type": "reaction", "comment_types": ["page"]
        }))
        .unwrap();
        let keys: Vec<_> = r
            .normalized()
            .unwrap()
            .reactions
            .into_iter()
            .map(|x| x.key)
            .collect();
        assert_eq!(keys, ["like", "love", "laugh", "wow", "sad", "angry"]);
    }

    #[test]
    fn ballots_are_checked() {
        let k = stars().normalized().unwrap();
        assert!(k.check_ballot(Some(5.0), None).is_ok());
        assert!(k.check_ballot(Some(0.0), None).is_err());
        assert!(k.check_ballot(Some(6.0), None).is_err());
        assert!(k.check_ballot(Some(2.5), None).is_err());
        assert!(k.check_ballot(Some(f64::NAN), None).is_err());
        assert!(k.check_ballot(None, Some("like")).is_err());
        let mut half = stars();
        half.half_stars = true;
        assert!(
            half.normalized()
                .unwrap()
                .check_ballot(Some(2.5), None)
                .is_ok()
        );
        let up: VoteKind = serde_json::from_value(serde_json::json!({
            "name": "helpful", "label": "Helpful", "type": "updown", "item_types": ["page"]
        }))
        .unwrap();
        let up = up.normalized().unwrap();
        assert!(up.check_ballot(Some(-1.0), None).is_ok());
        assert!(up.check_ballot(Some(0.0), None).is_err());
    }

    #[test]
    fn a_kind_must_accept_something_and_stay_in_its_type() {
        let mut k = stars();
        k.item_types.clear();
        assert!(k.normalized().is_err());
        let mut k = stars();
        k.reactions = default_reactions();
        assert!(k.normalized().is_err());
        let up: VoteKind = serde_json::from_value(serde_json::json!({
            "name": "up", "label": "Up", "type": "updown", "item_types": ["page"], "max": 5
        }))
        .unwrap();
        assert!(up.normalized().is_err());
    }

    #[test]
    fn permissions_are_generated_from_the_name() {
        let k = stars();
        assert_eq!(k.vote_permission(), "vote rating");
        assert_eq!(k.results_permission(), "view rating results");
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod visibility_and_scale_tests {
    use super::*;

    #[test]
    fn list_visibility_reads_the_documented_spelling() {
        for (text, want) in [
            ("self", ListVisibility::SelfOnly),
            ("public", ListVisibility::Public),
        ] {
            let kind: VoteKind = serde_json::from_value(serde_json::json!({
                "name": "k", "label": "K", "type": "updown", "item_types": ["page"],
                "list_visibility": text
            }))
            .unwrap();
            assert_eq!(kind.list_visibility, want);
        }
        let kind: VoteKind = serde_json::from_value(serde_json::json!({
            "name": "k", "label": "K", "type": "updown", "item_types": ["page"],
            "list_visibility": "public"
        }))
        .unwrap();
        let again: VoteKind = serde_json::from_value(serde_json::to_value(&kind).unwrap()).unwrap();
        assert_eq!(again.list_visibility, ListVisibility::Public);
    }

    #[test]
    fn a_half_star_scale_has_its_own_midpoint_and_accepts_half_a_star_as_a_prior() {
        let mut k: VoteKind = serde_json::from_value(serde_json::json!({
            "name": "k", "label": "K", "type": "stars", "item_types": ["page"],
            "half_stars": true
        }))
        .unwrap();
        assert_eq!(k.clone().normalized().unwrap().prior_mean, Some(2.75));
        k.prior_mean = Some(0.5);
        assert!(k.normalized().is_ok());
    }

    #[test]
    fn a_reaction_set_has_a_bound() {
        let mut k: VoteKind = serde_json::from_value(serde_json::json!({
            "name": "k", "label": "K", "type": "reaction", "item_types": ["page"]
        }))
        .unwrap();
        k.reactions = (0..=MAX_REACTIONS)
            .map(|i| Reaction {
                key: format!("r{i}"),
                label: "R".into(),
            })
            .collect();
        assert!(k.normalized().is_err());
    }
}
