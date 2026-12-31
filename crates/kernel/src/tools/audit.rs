//! The `tool_invocation` record: one row per invocation.
//!
//! Writes, proposals, applies and denials are recorded on every surface;
//! reads for every caller that is not an interactive browser session. Input
//! values the tool's schema marks `"x-sensitive": true` are replaced by
//! `"[redacted]"` before the row is written. Retention is site config
//! ([`RETENTION_CONFIG_KEY`], default [`DEFAULT_RETENTION_DAYS`]), pruned by
//! cron ([`prune`]).

use anyhow::{Context, Result};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::models::SiteConfig;
use crate::services::audit::{AuditActor, acting, bind_actor, sweep_network_actors};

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

/// What a call was asked, as its row keeps it.
#[derive(Debug, Clone)]
pub struct Input {
    full: Value,
}

impl Input {
    /// `full`, asked by `user` of the tool with this `schema`.
    pub fn new(_schema: Option<&Value>, full: Value, _user: Option<Uuid>) -> Self {
        Self { full }
    }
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
    pub input: Input,
    pub outcome: String,
    pub proposal_id: Option<Uuid>,
    pub duration_ms: i64,
}

/// Write one row, of the site the request or job is on (the main site outside
/// one). A network administrator's on a site names nobody, as an audit row
/// does ([`crate::services::audit`]).
///
/// # Errors
///
/// A database failure.
pub async fn write(pool: &PgPool, record: Record) -> Result<()> {
    let input = if record.input.full.to_string().len() > MAX_INPUT_BYTES {
        serde_json::json!({"_truncated": true})
    } else {
        record.input.full
    };
    let actor = AuditActor::current();
    bind_actor(
        concat!(
            acting!(),
            ", actor AS (INSERT INTO audit_network_actor (row_id, tenant_id, user_id, details) \
               SELECT $1, $2, $3, $13 FROM person WHERE network) \
             INSERT INTO tool_invocation (id, tenant_id, by_network, created, tool, effect, \
                 channel, user_id, credential_id, credential_kind, oauth_client_id, input, \
                 outcome, proposal_id, duration_ms) \
             SELECT $1, $2, network, $6, $7, $8, $9, CASE WHEN NOT network THEN $3 END, \
                    $10, $11, $12, \
                    CASE WHEN network THEN audit_without_person($13, words) ELSE $13 END, \
                    $14, $15, $16 \
             FROM person"
        ),
        Uuid::now_v7(),
        crate::tenant_scope::write_tenant(),
        record.user_id,
        &actor.ip,
    )
    .bind(chrono::Utc::now().timestamp())
    .bind(record.tool)
    .bind(record.effect)
    .bind(record.channel)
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
            sweep_network_actors(pool).await?;
            return Ok(total);
        }
    }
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
