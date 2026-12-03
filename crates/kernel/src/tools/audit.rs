//! The `tool_invocation` record: one row per invocation.
//!
//! Writes, proposals, applies and denials are recorded on every surface;
//! reads for every caller that is not an interactive browser session. Input
//! values the tool's schema marks `"x-sensitive": true` are replaced by
//! `"[redacted]"` before the row is written. Retention is site config
//! ([`RETENTION_CONFIG_KEY`], default [`DEFAULT_RETENTION_DAYS`]), pruned by
//! cron ([`prune`]).

use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::models::SiteConfig;

/// What replaces a sensitive value.
pub const REDACTED: &str = "[redacted]";

/// Site config key holding the retention in days.
pub const RETENTION_CONFIG_KEY: &str = "tools.audit_retention_days";

/// Days a row is kept when the site has not said.
pub const DEFAULT_RETENTION_DAYS: i64 = 90;

/// Largest input, serialized, a row stores. A larger one is replaced by a
/// marker so the table cannot be used as free storage.
const MAX_INPUT_BYTES: usize = 64 * 1024;

/// Deepest schema traversal redaction follows.
const MAX_DEPTH: usize = 64;

/// Most days a row can be kept (100 years), so the cutoff cannot overflow.
const MAX_RETENTION_DAYS: i64 = 36_500;

/// Rows deleted per transaction when pruning.
const PRUNE_BATCH: i64 = 5_000;

/// `input` with every value its `schema` marks `x-sensitive` replaced.
///
/// Walks `properties`, `items`, `additionalProperties`, `$ref` into `$defs`,
/// and the `anyOf`/`oneOf`/`allOf` branches. The input is not changed.
pub fn redact(schema: &Value, input: &Value) -> Value {
    redact_at(schema, schema, input, 0)
}

fn redact_at(root: &Value, schema: &Value, value: &Value, depth: usize) -> Value {
    // Too deep to follow the schema: a secret may sit below, so store none of it.
    if depth > MAX_DEPTH {
        return Value::String(REDACTED.to_string());
    }
    let Some(schema_map) = schema.as_object() else {
        return value.clone();
    };
    if schema_map.get("x-sensitive").and_then(Value::as_bool) == Some(true) {
        return Value::String(REDACTED.to_string());
    }
    let mut value = value.clone();
    if let Some(target) = schema_map.get("$ref").and_then(Value::as_str)
        && let Some(path) = target.strip_prefix('#')
        && let Some(resolved) = root.pointer(path)
    {
        value = redact_at(root, resolved, &value, depth + 1);
    }
    for key in ["anyOf", "oneOf", "allOf"] {
        if let Some(branches) = schema_map.get(key).and_then(Value::as_array) {
            for branch in branches {
                value = redact_at(root, branch, &value, depth + 1);
            }
        }
    }
    match &mut value {
        Value::Object(map) => {
            let properties = schema_map.get("properties").and_then(Value::as_object);
            let additional = schema_map.get("additionalProperties");
            for (key, entry) in map.iter_mut() {
                let sub = properties
                    .and_then(|p| p.get(key))
                    .or_else(|| additional.filter(|a| a.is_object()));
                if let Some(sub) = sub {
                    *entry = redact_at(root, sub, entry, depth + 1);
                }
            }
        }
        Value::Array(items) => {
            if let Some(sub) = schema_map.get("items") {
                for entry in items.iter_mut() {
                    *entry = redact_at(root, sub, entry, depth + 1);
                }
            }
        }
        _ => {}
    }
    value
}

/// One row to write.
#[derive(Debug, Clone)]
pub struct Record {
    pub tool: String,
    pub effect: String,
    pub channel: String,
    pub user_id: Option<Uuid>,
    pub credential_id: Option<Uuid>,
    pub credential_kind: String,
    pub oauth_client_id: Option<String>,
    pub input: Value,
    pub outcome: String,
    pub proposal_id: Option<Uuid>,
    pub duration_ms: i64,
}

/// Write one row.
///
/// # Errors
///
/// A database failure.
pub async fn write(pool: &PgPool, record: Record) -> Result<()> {
    let input = if record.input.to_string().len() > MAX_INPUT_BYTES {
        serde_json::json!({"_truncated": true})
    } else {
        record.input
    };
    sqlx::query(
        "INSERT INTO tool_invocation (id, created, tool, effect, channel, user_id, \
         credential_id, credential_kind, oauth_client_id, input, outcome, proposal_id, \
         duration_ms) VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13)",
    )
    .bind(Uuid::now_v7())
    .bind(chrono::Utc::now().timestamp())
    .bind(record.tool)
    .bind(record.effect)
    .bind(record.channel)
    .bind(record.user_id)
    .bind(record.credential_id)
    .bind(record.credential_kind)
    .bind(record.oauth_client_id)
    .bind(input)
    .bind(record.outcome)
    .bind(record.proposal_id)
    .bind(record.duration_ms)
    .execute(pool)
    .await
    .context("failed to write the tool invocation")?;
    Ok(())
}

/// The retention in days: the site's setting when it is a positive whole
/// number, otherwise [`DEFAULT_RETENTION_DAYS`].
pub async fn retention_days(pool: &PgPool) -> Result<i64> {
    let value = SiteConfig::get(pool, RETENTION_CONFIG_KEY)
        .await
        .context("failed to read the tool audit retention")?;
    Ok(value
        .and_then(|value| {
            value
                .as_i64()
                .or_else(|| value.as_str().and_then(|s| s.trim().parse().ok()))
        })
        .filter(|days| *days > 0)
        .map_or(DEFAULT_RETENTION_DAYS, |days| days.min(MAX_RETENTION_DAYS)))
}

/// Delete rows older than the retention. Returns how many.
///
/// # Errors
///
/// A database failure.
pub async fn prune(pool: &PgPool) -> Result<u64> {
    let days = retention_days(pool).await?;
    let cutoff = chrono::Utc::now().timestamp() - days * 86_400;
    let mut total = 0;
    // In batches, each committed, so a timeout keeps the progress made.
    loop {
        let result = sqlx::query(
            "DELETE FROM tool_invocation WHERE id IN \
             (SELECT id FROM tool_invocation WHERE created < $1 LIMIT $2)",
        )
        .bind(cutoff)
        .bind(PRUNE_BATCH)
        .execute(pool)
        .await
        .context("failed to prune tool invocations")?;
        total += result.rows_affected();
        if result.rows_affected() < PRUNE_BATCH as u64 {
            return Ok(total);
        }
    }
}

/// A row, as the report lists it.
#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Row {
    pub id: Uuid,
    pub created: i64,
    pub tool: String,
    pub effect: String,
    pub channel: String,
    pub user_id: Option<Uuid>,
    pub user_name: Option<String>,
    pub credential_kind: String,
    pub outcome: String,
    pub duration_ms: i64,
    pub input: Value,
}

/// What the report filters on.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    pub tool: Option<String>,
    pub effect: Option<String>,
    pub channel: Option<String>,
    pub outcome: Option<String>,
    pub user: Option<String>,
}

/// One page of rows, newest first, and how many match.
///
/// # Errors
///
/// A database failure.
pub async fn list(
    pool: &PgPool,
    filter: &Filter,
    limit: i64,
    offset: i64,
) -> Result<(Vec<Row>, i64)> {
    let total: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM tool_invocation t LEFT JOIN users u ON u.id = t.user_id \
         WHERE ($1::text IS NULL OR t.tool = $1) \
         AND ($2::text IS NULL OR t.effect = $2) \
         AND ($3::text IS NULL OR t.channel = $3) \
         AND ($4::text IS NULL OR t.outcome = $4) \
         AND ($5::text IS NULL OR u.name ILIKE '%' || $5 || '%')",
    )
    .bind(&filter.tool)
    .bind(&filter.effect)
    .bind(&filter.channel)
    .bind(&filter.outcome)
    .bind(&filter.user)
    .fetch_one(pool)
    .await
    .context("failed to count tool invocations")?;
    let rows = sqlx::query_as::<_, Row>(
        "SELECT t.id, t.created, t.tool, t.effect, t.channel, t.user_id, u.name AS user_name, \
         t.credential_kind, t.outcome, t.duration_ms, t.input \
         FROM tool_invocation t LEFT JOIN users u ON u.id = t.user_id \
         WHERE ($1::text IS NULL OR t.tool = $1) \
         AND ($2::text IS NULL OR t.effect = $2) \
         AND ($3::text IS NULL OR t.channel = $3) \
         AND ($4::text IS NULL OR t.outcome = $4) \
         AND ($5::text IS NULL OR u.name ILIKE '%' || $5 || '%') \
         ORDER BY t.created DESC, t.id DESC LIMIT $6 OFFSET $7",
    )
    .bind(&filter.tool)
    .bind(&filter.effect)
    .bind(&filter.channel)
    .bind(&filter.outcome)
    .bind(&filter.user)
    .bind(limit)
    .bind(offset)
    .fetch_all(pool)
    .await
    .context("failed to list tool invocations")?;
    Ok((rows, total))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_below_the_traversal_limit_is_not_stored() {
        // A schema nested far deeper than redaction follows, secret at the leaf.
        let mut schema = serde_json::json!({"type": "string", "x-sensitive": true});
        let mut input = serde_json::json!("hunter2");
        for _ in 0..(MAX_DEPTH + 10) {
            schema = serde_json::json!({"type": "object", "properties": {"a": schema}});
            input = serde_json::json!({"a": input});
        }
        let stored = redact(&schema, &input).to_string();
        assert!(!stored.contains("hunter2"), "{stored}");
    }

    #[test]
    fn a_shallow_secret_is_redacted() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {"token": {"type": "string", "x-sensitive": true}, "n": {"type": "integer"}}
        });
        let stored = redact(&schema, &serde_json::json!({"token": "s", "n": 1}));
        assert_eq!(stored, serde_json::json!({"token": REDACTED, "n": 1}));
    }
}
