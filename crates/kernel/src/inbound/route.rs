//! Routing a verified event to a tenant.
//!
//! The tenant an event names is a claim, not a fact: a provider's connected
//! account can write any metadata it likes, so the owning plugin checks it
//! again before acting (`docs/design/inbound-events.md`).

use sqlx::PgPool;
use uuid::Uuid;

use super::endpoint::{Endpoint, RuleKind};
use super::scheme::json_path;

/// The tenant an event goes to and the rule that chose it, or `None` when no
/// rule resolves: such an event is stored `unrouted`, never given a default tenant.
pub async fn resolve(
    pool: &PgPool,
    endpoint: &Endpoint,
    body: &serde_json::Value,
) -> Result<Option<(Uuid, serde_json::Value)>, sqlx::Error> {
    if let Some(tenant) = endpoint.spec.tenant {
        return Ok(Some((tenant, serde_json::json!({ "fixed": true }))));
    }
    for rule in &endpoint.spec.rules {
        let Some(value) = json_path(body, &rule.path) else {
            continue;
        };
        let tenant =
            match rule.kind {
                RuleKind::Tenant => match Uuid::parse_str(&value) {
                    Ok(id) => active_tenant(pool, id).await?,
                    Err(_) => None,
                },
                RuleKind::Lookup => sqlx::query_scalar(
                    "SELECT r.tenant_id FROM inbound_route r JOIN tenant t ON t.id = r.tenant_id \
                 WHERE r.endpoint_id = $1 AND r.route_value = $2 AND t.status",
                )
                .bind(&endpoint.id)
                .bind(&value)
                .fetch_optional(pool)
                .await?,
            };
        if let Some(tenant) = tenant {
            return Ok(Some((tenant, serde_json::json!(rule))));
        }
    }
    Ok(None)
}

async fn active_tenant(pool: &PgPool, id: Uuid) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar("SELECT id FROM tenant WHERE id = $1 AND status")
        .bind(id)
        .fetch_optional(pool)
        .await
}
