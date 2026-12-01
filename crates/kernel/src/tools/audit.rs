//! One audit row per invocation (B419a design §5): the kernel table
//! `tool_invocation`, not gated on the `trovato_audit_log` plugin.

use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::tap::UserContext;
use crate::tools::definition::Channel;
use crate::tools::definition::Effect;
use crate::tools::registry;

/// How an invocation ended, for the `outcome` column.
#[derive(Debug, Clone, Copy)]
pub enum Outcome {
    /// The handler ran and returned successfully.
    Ok,
    /// The invoker refused, or the handler failed; the word names which
    /// [`crate::tools::ToolError`] variant.
    Error(&'static str),
}

impl Outcome {
    /// The word stored in the `outcome` column.
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Ok => "ok",
            Outcome::Error(kind) => kind,
        }
    }
}

/// One invocation, ready to be written.
pub struct NewInvocation<'a> {
    /// The tool's name.
    pub tool: &'a str,
    /// The tool's declared effect.
    pub effect: Effect,
    /// The surface the call arrived through.
    pub channel: Channel,
    /// Who called.
    pub principal: &'a UserContext,
    /// The raw input, redacted before it is stored (see [`redact`]).
    pub input: &'a Value,
    /// How the call ended.
    pub outcome: Outcome,
    /// How long the call took, end to end.
    pub duration_ms: i64,
}

/// Write one row. Best effort: a failure is logged and swallowed, the way
/// [`crate::services::audit::AuditTrail::record`] already treats a write
/// whose change has already happened — refusing the caller's answer because
/// its own audit row could not be written would be a worse failure than a
/// gap in the log.
pub async fn record(pool: &PgPool, new: NewInvocation<'_>) {
    let input = registry()
        .get(new.tool)
        .map(|def| redact(def.input_schema(), new.input))
        .unwrap_or_else(|| new.input.clone());
    let user_id = (!new.principal.id.is_nil()).then_some(new.principal.id);

    let result = sqlx::query(
        r#"
        INSERT INTO tool_invocation
            (id, created, tool, effect, channel, user_id, input, outcome, duration_ms)
        VALUES ($1, EXTRACT(EPOCH FROM NOW())::bigint, $2, $3, $4, $5, $6, $7, $8)
        "#,
    )
    .bind(Uuid::now_v7())
    .bind(new.tool)
    .bind(new.effect.as_str())
    .bind(new.channel.as_str())
    .bind(user_id)
    .bind(&input)
    .bind(new.outcome.as_str())
    .bind(new.duration_ms)
    .execute(pool)
    .await;

    if let Err(e) = result {
        tracing::error!(error = %e, tool = new.tool, "failed to write a tool_invocation row");
    }
}

/// `input` with every property `schema` marks `"x-sensitive": true`
/// replaced by `"[redacted]"`, recursively through nested object schemas.
/// Properties `schema` does not mention are left exactly as they were.
pub fn redact(schema: &Value, input: &Value) -> Value {
    let mut value = input.clone();
    redact_in_place(schema, &mut value);
    value
}

fn redact_in_place(schema: &Value, value: &mut Value) {
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return;
    };
    let Value::Object(map) = value else {
        return;
    };
    for (key, property_schema) in properties {
        let Some(entry) = map.get_mut(key) else {
            continue;
        };
        if property_schema.get("x-sensitive").and_then(Value::as_bool) == Some(true) {
            *entry = Value::String("[redacted]".to_string());
        } else {
            redact_in_place(property_schema, entry);
        }
    }
}

/// A row as `/admin/reports/tools` lists it.
#[derive(Debug, Clone, serde::Serialize, sqlx::FromRow)]
pub struct ToolInvocationRow {
    pub id: Uuid,
    pub created: i64,
    pub tool: String,
    pub effect: String,
    pub channel: String,
    pub user_id: Option<Uuid>,
    pub outcome: String,
    pub duration_ms: i64,
}

/// What `/admin/reports/tools` filters by.
#[derive(Debug, Clone, Default)]
pub struct ToolInvocationFilter {
    /// The tool's exact name.
    pub tool: Option<String>,
    /// The surface it arrived through.
    pub channel: Option<String>,
    /// `ok`, or one `ToolError` kind (`forbidden`, `rate_limited`, ...).
    pub outcome: Option<String>,
}

const FILTER_SQL: &str = "WHERE ($1::text IS NULL OR tool = $1) \
     AND ($2::text IS NULL OR channel = $2) \
     AND ($3::text IS NULL OR outcome = $3)";

/// One page of invocation rows matching `filter`, newest first unless
/// `order_by` says otherwise, and the total matching.
pub async fn list(
    pool: &PgPool,
    filter: &ToolInvocationFilter,
    order_by: Option<&str>,
    limit: i64,
    offset: i64,
) -> Result<(Vec<ToolInvocationRow>, i64), sqlx::Error> {
    let order_by = order_by.unwrap_or("created DESC");
    let list_sql = format!(
        "SELECT id, created, tool, effect, channel, user_id, outcome, duration_ms \
         FROM tool_invocation {FILTER_SQL} ORDER BY {order_by}, id DESC LIMIT $4 OFFSET $5"
    );
    let rows = sqlx::query_as::<_, ToolInvocationRow>(sqlx::AssertSqlSafe(list_sql))
        .bind(&filter.tool)
        .bind(&filter.channel)
        .bind(&filter.outcome)
        .bind(limit)
        .bind(offset)
        .fetch_all(pool)
        .await?;
    let count_sql = format!("SELECT count(*) FROM tool_invocation {FILTER_SQL}");
    let total: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(count_sql))
        .bind(&filter.tool)
        .bind(&filter.channel)
        .bind(&filter.outcome)
        .fetch_one(pool)
        .await?;
    Ok((rows, total))
}

/// Delete rows older than `retention_days`. Returns how many rows went.
pub async fn prune(pool: &PgPool, retention_days: i64) -> Result<u64, sqlx::Error> {
    let cutoff = chrono::Utc::now().timestamp() - retention_days.max(0) * 86_400;
    let result = sqlx::query("DELETE FROM tool_invocation WHERE created < $1")
        .bind(cutoff)
        .execute(pool)
        .await?;
    Ok(result.rows_affected())
}

/// The `site_config` key `tool_invocation`'s retention lives under, as
/// `{"retention_days": N}`.
const RETENTION_CONFIG_KEY: &str = "tool_invocation";

/// Default retention, in days, when the site has not configured one.
pub const DEFAULT_RETENTION_DAYS: i64 = 90;

/// The configured retention window, in days, or [`DEFAULT_RETENTION_DAYS`]
/// when the site has not set one.
pub async fn retention_days(pool: &PgPool) -> i64 {
    match crate::models::SiteConfig::get(pool, RETENTION_CONFIG_KEY).await {
        Ok(Some(value)) => value
            .get("retention_days")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or(DEFAULT_RETENTION_DAYS),
        _ => DEFAULT_RETENTION_DAYS,
    }
}

/// Set the retention window, in days, for `tool_invocation`.
pub async fn set_retention_days(pool: &PgPool, days: i64) -> anyhow::Result<()> {
    crate::models::SiteConfig::set(
        pool,
        RETENTION_CONFIG_KEY,
        serde_json::json!({"retention_days": days}),
    )
    .await
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn redact_replaces_marked_properties_only() {
        let schema = json!({
            "type": "object",
            "properties": {
                "password": {"type": "string", "x-sensitive": true},
                "name": {"type": "string"},
            },
        });
        let input = json!({"password": "hunter2", "name": "kept"});
        let redacted = redact(&schema, &input);
        assert_eq!(redacted["password"], json!("[redacted]"));
        assert_eq!(redacted["name"], json!("kept"));
    }

    #[test]
    fn redact_recurses_into_nested_objects() {
        let schema = json!({
            "type": "object",
            "properties": {
                "auth": {
                    "type": "object",
                    "properties": {
                        "token": {"type": "string", "x-sensitive": true},
                    },
                },
            },
        });
        let input = json!({"auth": {"token": "secret"}});
        let redacted = redact(&schema, &input);
        assert_eq!(redacted["auth"]["token"], json!("[redacted]"));
    }

    #[test]
    fn redact_leaves_input_with_no_sensitive_properties_untouched() {
        let schema = json!({"type": "object", "properties": {"name": {"type": "string"}}});
        let input = json!({"name": "a", "extra": 1});
        assert_eq!(redact(&schema, &input), input);
    }

    #[test]
    fn outcome_as_str() {
        assert_eq!(Outcome::Ok.as_str(), "ok");
        assert_eq!(Outcome::Error("forbidden").as_str(), "forbidden");
    }
}
