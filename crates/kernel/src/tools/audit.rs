//! The `tool_invocation` record: one row per invocation.
//!
//! Writes, proposals, applies and denials are recorded on every surface;
//! reads for every caller that is not an interactive browser session. Input
//! values the tool's schema marks `"x-sensitive": true` are replaced by
//! `"[redacted]"` before the row is written. Retention is site config
//! ([`RETENTION_CONFIG_KEY`], default [`DEFAULT_RETENTION_DAYS`]), pruned by
//! cron ([`prune`]).

use std::collections::HashSet;

use anyhow::{Context, Result};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

use crate::content::kind::PROFILE_TYPE;
use crate::models::SiteConfig;
use crate::models::tenant::DEFAULT_TENANT_ID;
use crate::services::audit::{acting, bind_actor, sweep_network_actors};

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

/// What a call was asked: as its row keeps it, and as the row of a network
/// administrator's call keeps it on a site.
#[derive(Debug, Clone)]
pub struct Input {
    full: Value,
    bare: Value,
}

impl Input {
    /// `full`, asked by `user` of the tool with this `schema` (`None` when no
    /// tool has the name).
    pub fn new(schema: Option<&Value>, full: Value, user: Option<Uuid>) -> Self {
        // The main site keeps it whole whoever asks.
        let bare = if crate::tenant_scope::write_tenant() == DEFAULT_TENANT_ID {
            Value::Null
        } else {
            let mut names = HashSet::new();
            if let Some(schema) = schema {
                property_names(schema, 0, &mut names);
            }
            bare(&full, &names, user)
        };
        Self { full, bare }
    }
}

/// Every property a schema names, at any depth.
fn property_names<'s>(schema: &'s Value, depth: usize, names: &mut HashSet<&'s str>) {
    if depth > MAX_DEPTH {
        return;
    }
    match schema {
        Value::Object(map) => {
            if let Some(properties) = map.get("properties").and_then(Value::as_object) {
                names.extend(properties.keys().map(String::as_str));
            }
            for value in map.values() {
                property_names(value, depth + 1, names);
            }
        }
        Value::Array(values) => {
            for value in values {
                property_names(value, depth + 1, names);
            }
        }
        _ => {}
    }
}

/// `input` without its text: ids, numbers and booleans stay, under the names the
/// tool's schema gives them. Every other text goes whatever it says, because one
/// left out for being the caller's name would tell that it is. So does the
/// caller's own id, which nobody can guess.
fn bare(input: &Value, names: &HashSet<&str>, user: Option<Uuid>) -> Value {
    match input {
        Value::String(text) => match Uuid::parse_str(text) {
            Ok(id) if Some(id) != user => input.clone(),
            _ => Value::String(REDACTED.to_string()),
        },
        Value::Array(values) => values.iter().map(|v| bare(v, names, user)).collect(),
        Value::Object(map) => Value::Object(
            map.iter()
                .filter(|(key, _)| names.contains(key.as_str()))
                .map(|(key, value)| (key.clone(), bare(value, names, user)))
                .collect(),
        ),
        _ => input.clone(),
    }
}

/// `input` as the row of a call about a person's profile keeps it: which item and
/// language, and nothing that was written. A profile's values are for the person
/// and who administers accounts, and a row is read by others.
fn of_profile(input: &Value) -> Value {
    let Value::Object(map) = input else {
        return input.clone();
    };
    let kept = |key: &str, value: &Value| match value {
        Value::String(text) => {
            let tag = |c: char| c.is_ascii_alphanumeric() || c == '-';
            Uuid::parse_str(text).is_ok()
                || (key == "language" && text.len() <= 35 && text.chars().all(tag))
                || (key == "content_type" && text == PROFILE_TYPE)
        }
        _ => false,
    };
    map.iter()
        .map(|(key, value)| {
            let value = if kept(key, value) {
                value.clone()
            } else {
                Value::String(REDACTED.to_string())
            };
            (key.clone(), value)
        })
        .collect()
}

/// The tools that are given values for the item their `id` names.
const WRITE_VALUES: [&str; 2] = ["item_update", "item_translation_save"];

/// The item a call names as the one it is about.
pub(super) fn named_item(input: &Value) -> Option<Uuid> {
    let id = input.get("id").and_then(Value::as_str)?;
    Uuid::parse_str(id).ok()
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
/// does ([`crate::services::audit`]): it keeps an input without its text (`bare`), no id of the
/// credential or proposal, and of a tool nobody has not the name it was called
/// by, which is the caller's to choose. `audit_network_actor` has them all.
///
/// A call that gives values keeps them only where its `id` names an item of
/// this site (of any, on the main site) that is neither a profile nor a translation of one. So a profile's are kept for no
/// reader (`of_profile`), also where the caller named the account in its place, or
/// the profile is gone.
///
/// # Errors
///
/// A database failure.
pub async fn write(pool: &PgPool, record: Record) -> Result<()> {
    let item = named_item(&record.input.full);
    let mut gives_values = WRITE_VALUES.contains(&record.tool.as_str());
    let Input { full, bare } = if record.input.full.to_string().len() > MAX_INPUT_BYTES {
        // Nothing it was given is left.
        gives_values = false;
        let marker = serde_json::json!({"_truncated": true});
        Input {
            full: marker.clone(),
            bare: marker,
        }
    } else {
        record.input
    };
    let makes_profile = record.tool == "item_create"
        && full.get("content_type").and_then(Value::as_str) == Some(PROFILE_TYPE);
    let (full, bare) = if makes_profile {
        (of_profile(&full), of_profile(&bare))
    } else {
        (full, bare)
    };
    let (full_of_profile, bare_of_profile) = (of_profile(&full), of_profile(&bare));
    bind_actor(
        concat!(
            acting!(),
            ", about AS MATERIALIZED (SELECT $20::bool AND NOT EXISTS (SELECT 1 FROM item i \
                 WHERE i.id = $17::uuid \
                   AND (i.tenant_id = $2::uuid OR $2::uuid = '0193a5a0-0001-7000-8000-000000000001') \
                   AND i.kind <> 4 AND NOT (i.kind = 8 AND EXISTS ( \
                       SELECT 1 FROM item o WHERE o.id = i.host_id AND o.kind = 4))) AS profile) \
             , actor AS (INSERT INTO audit_network_actor (row_id, tenant_id, user_id, entity_id, \
                 details, credential_id, oauth_client_id, proposal_id) \
               SELECT $1, $2, $3, $6::text, CASE WHEN about.profile THEN $18::jsonb ELSE $12::jsonb END, $9::uuid, $11::text, $14::uuid \
               FROM person, about WHERE network) \
             INSERT INTO tool_invocation (id, tenant_id, by_network, created, tool, effect, \
                 channel, user_id, credential_id, credential_kind, oauth_client_id, input, \
                 outcome, proposal_id, duration_ms) \
             SELECT $1, $2, network, $5, \
                    CASE WHEN network AND $7::text = 'unknown' THEN 'unknown' ELSE $6::text END, \
                    $7::text, $8, \
                    CASE WHEN NOT network AND NOT stranger THEN $3 END, \
                    CASE WHEN NOT network THEN $9::uuid END, $10, \
                    CASE WHEN NOT network THEN $11::text END, \
                    CASE WHEN network AND about.profile THEN $19::jsonb WHEN network THEN $16::jsonb \
                         WHEN about.profile THEN $18::jsonb ELSE $12::jsonb END, $13, \
                    CASE WHEN NOT network THEN $14::uuid END, $15 \
             FROM person, about"
        ),
        Uuid::now_v7(),
        crate::tenant_scope::write_tenant(),
        record.user_id,
    )
    .bind(chrono::Utc::now().timestamp())
    .bind(record.tool)
    .bind(record.effect)
    .bind(record.channel)
    .bind(record.credential_id)
    .bind(record.credential_kind)
    .bind(record.oauth_client_id)
    .bind(full)
    .bind(record.outcome)
    .bind(record.proposal_id)
    .bind(record.duration_ms)
    .bind(bare)
    .bind(item)
    .bind(full_of_profile)
    .bind(bare_of_profile)
    .bind(gives_values)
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
    fn a_bare_input_has_no_text_but_ids() {
        let schema = serde_json::json!({
            "type": "object",
            "properties": {
                "id": {"type": "string"}, "by": {"type": "string"}, "label": {"type": "string"},
                "n": {"type": "integer"}, "on": {"type": "boolean"},
                "rows": {"type": "array", "items": {"$ref": "#/$defs/row"}},
            },
            "$defs": {"row": {"type": "object", "properties": {"x": {"type": "number"}}}},
        });
        let mut names = HashSet::new();
        property_names(&schema, 0, &mut names);
        let (id, me) = (Uuid::now_v7(), Uuid::now_v7());
        let input = serde_json::json!({
            "id": id, "by": me, "label": "jane", "n": 1, "on": true,
            "rows": [{"x": 1.5, "jane": 2}], "jane": 1,
        });
        assert_eq!(
            bare(&input, &names, Some(me)),
            serde_json::json!({
                "id": id, "by": REDACTED, "label": REDACTED, "n": 1, "on": true,
                "rows": [{"x": 1.5}],
            })
        );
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
