//! Inbound endpoints: what `/_in/{id}` means, and the checks that keep a
//! malformed or dangerous one from being created.

use serde::{Deserialize, Serialize};
use sqlx::{PgPool, Row};
use uuid::Uuid;

use super::scheme;

/// Headers an endpoint may never keep: they carry credentials.
pub const FORBIDDEN_HEADERS: [&str; 3] = ["cookie", "authorization", "proxy-authorization"];

const MAX_KEPT_HEADERS: usize = 16;
const MAX_RULES: usize = 8;
const MAX_PATH_DEPTH: usize = 8;

/// How a rule's value names a tenant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RuleKind {
    /// The value is a tenant id, accepted when that tenant exists and is active.
    Tenant,
    /// The value is looked up in `inbound_route`, which the owning plugin keeps.
    Lookup,
}

/// One routing rule: where in the verified JSON body to read, and what the
/// value means.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Rule {
    pub path: String,
    pub kind: RuleKind,
}

/// What a caller supplies to create an endpoint.
#[derive(Debug, Clone)]
pub struct Spec {
    pub plugin_name: String,
    pub scheme: String,
    pub options: serde_json::Value,
    /// Lowercase names of the request headers stored with each event.
    pub keep_headers: Vec<String>,
    /// Every event goes to this tenant. Exclusive with `rules`.
    pub tenant: Option<Uuid>,
    /// Tried in order, the first that resolves wins. Exclusive with `tenant`.
    pub rules: Vec<Rule>,
}

/// A stored endpoint.
#[derive(Debug, Clone)]
pub struct Endpoint {
    pub id: String,
    pub enabled: bool,
    pub spec: Spec,
}

/// Why an endpoint was refused or could not be stored.
#[derive(Debug, thiserror::Error)]
pub enum EndpointError {
    #[error("invalid endpoint: {0}")]
    Invalid(String),
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

fn invalid<T>(why: impl Into<String>) -> Result<T, EndpointError> {
    Err(EndpointError::Invalid(why.into()))
}

/// Whether `path` is 1 to 8 dot separated segments of `[A-Za-z0-9_]`.
pub fn valid_path(path: &str) -> bool {
    let mut depth = 0;
    path.split('.').all(|segment| {
        depth += 1;
        !segment.is_empty()
            && segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_')
    }) && depth <= MAX_PATH_DEPTH
}

fn validate(spec: &Spec) -> Result<(), EndpointError> {
    if spec.plugin_name.is_empty() || spec.plugin_name.len() > 64 {
        return invalid("the plugin name must be 1 to 64 characters");
    }
    let Some(scheme) = scheme::lookup(&spec.scheme) else {
        return invalid(format!("unknown scheme {}", spec.scheme));
    };
    scheme.validate_options(&spec.options).or_else(invalid)?;
    if spec.keep_headers.len() > MAX_KEPT_HEADERS {
        return invalid(format!("at most {MAX_KEPT_HEADERS} headers may be kept"));
    }
    for name in &spec.keep_headers {
        let plain = !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-');
        if !plain || FORBIDDEN_HEADERS.contains(&name.as_str()) {
            return invalid(format!("header {name} cannot be kept"));
        }
    }
    match (&spec.tenant, spec.rules.len()) {
        (Some(_), 0) => {}
        (None, 1..=MAX_RULES) => {
            if let Some(rule) = spec.rules.iter().find(|r| !valid_path(&r.path)) {
                return invalid(format!("routing path {} is not valid", rule.path));
            }
        }
        _ => return invalid("give either one tenant or 1 to 8 routing rules"),
    }
    Ok(())
}

/// Create an endpoint and return its id: 128 random bits, URL safe.
pub async fn create(pool: &PgPool, spec: Spec) -> Result<String, EndpointError> {
    validate(&spec)?;
    let id = hex::encode(rand::random::<[u8; 16]>());
    let rules = (!spec.rules.is_empty()).then(|| serde_json::json!(spec.rules));
    sqlx::query(
        "INSERT INTO inbound_endpoint \
         (id, plugin_name, scheme, options, keep_headers, tenant_id, rules) \
         VALUES ($1, $2, $3, $4, $5, $6, $7)",
    )
    .bind(&id)
    .bind(&spec.plugin_name)
    .bind(&spec.scheme)
    .bind(&spec.options)
    .bind(&spec.keep_headers)
    .bind(spec.tenant)
    .bind(rules)
    .execute(pool)
    .await?;
    Ok(id)
}

/// The endpoint with `id`, enabled or not.
pub async fn get(pool: &PgPool, id: &str) -> Result<Option<Endpoint>, sqlx::Error> {
    let Some(row) = sqlx::query(
        "SELECT plugin_name, scheme, options, keep_headers, enabled, tenant_id, rules \
         FROM inbound_endpoint WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    let rules: Option<serde_json::Value> = row.try_get("rules")?;
    Ok(Some(Endpoint {
        id: id.to_string(),
        enabled: row.try_get("enabled")?,
        spec: Spec {
            plugin_name: row.try_get("plugin_name")?,
            scheme: row.try_get("scheme")?,
            options: row.try_get("options")?,
            keep_headers: row.try_get("keep_headers")?,
            tenant: row.try_get("tenant_id")?,
            // Unreadable rules fail the request (503) rather than route nothing.
            rules: rules
                .map(serde_json::from_value)
                .transpose()
                .map_err(|e| sqlx::Error::Decode(e.into()))?
                .unwrap_or_default(),
        },
    }))
}

/// Stop answering for `id`. Its stored events stay.
pub async fn disable(pool: &PgPool, id: &str) -> Result<bool, sqlx::Error> {
    sqlx::query("UPDATE inbound_endpoint SET enabled = false WHERE id = $1 AND enabled")
        .bind(id)
        .execute(pool)
        .await
        .map(|done| done.rows_affected() > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_paths_are_shallow_plain_segments() {
        for ok in [
            "id",
            "data.object.metadata.trovato_tenant",
            "a.b.c.d.e.f.g.h",
        ] {
            assert!(valid_path(ok), "{ok}");
        }
        for bad in [
            "",
            ".",
            "a..b",
            "a.",
            "a.b.c.d.e.f.g.h.i",
            "a[0]",
            "a-b",
            "a b",
            "é",
        ] {
            assert!(!valid_path(bad), "{bad:?}");
        }
    }
}
