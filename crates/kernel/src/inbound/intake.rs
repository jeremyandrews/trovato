//! Receiving one provider event: verify, route, then store it once and queue
//! its job in one transaction, so no event is acknowledged without a job and
//! no duplicate runs twice.

use axum::http::HeaderMap;
use sqlx::{PgPool, Row};

use super::endpoint::{self, FORBIDDEN_HEADERS};
use super::{route, scheme};
use crate::host::enqueue_for_tenant;

/// The queue every event's job is on, in its owning plugin.
pub const QUEUE: &str = "inbound";

/// Why an event was not accepted, as the route answers it.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// 404: no such endpoint, or it is disabled (the same answer for both).
    NotFound,
    /// 400: unsigned, badly signed, no usable event id, or a body routing needs as JSON.
    Bad,
    /// 429: a `none` endpoint already has its cap of events queued.
    Limited,
    /// 503: the database failed or the operator's key is missing; the provider retries.
    Unavailable,
}

impl From<sqlx::Error> for Refused {
    fn from(e: sqlx::Error) -> Self {
        tracing::error!(error = %e, "inbound event not stored");
        Self::Unavailable
    }
}

/// Verify and store one event for `endpoint_id`. `Ok` means it is stored (or
/// already was) and the provider may be told 200.
pub async fn receive(
    pool: &PgPool,
    endpoint_id: &str,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<(), Refused> {
    let endpoint = endpoint::get(pool, endpoint_id)
        .await?
        .filter(|e| e.enabled)
        .ok_or(Refused::NotFound)?;
    let scheme = scheme::lookup(&endpoint.spec.scheme).ok_or(Refused::Unavailable)?;
    let verified = scheme
        .verify(&endpoint, headers, body, &|name| std::env::var(name).ok())
        .map_err(|r| match r {
            scheme::Refusal::Rejected => Refused::Bad,
            scheme::Refusal::Unavailable => Refused::Unavailable,
        })?;
    let json = if endpoint.spec.rules.is_empty() {
        serde_json::Value::Null
    } else {
        serde_json::from_slice(body).map_err(|_| Refused::Bad)?
    };
    let routed = route::resolve(pool, &endpoint, &json).await?;
    let kept: serde_json::Map<_, _> = endpoint
        .spec
        .keep_headers
        .iter()
        .filter(|name| !FORBIDDEN_HEADERS.contains(&name.as_str()))
        .filter_map(|name| {
            let value = headers.get(name.as_str())?.to_str().ok()?;
            Some((name.clone(), serde_json::json!(value)))
        })
        .collect();

    let mut tx = pool.begin().await?;
    let cap = scheme.queued_cap(&endpoint);
    if cap.is_some() {
        // Admissions to a capped endpoint take turns, so two cannot both see one free slot.
        sqlx::query("SELECT 1 FROM inbound_endpoint WHERE id = $1 FOR UPDATE")
            .bind(&endpoint.id)
            .execute(&mut *tx)
            .await?;
    }
    let inserted: Option<i64> = sqlx::query_scalar(
        "INSERT INTO inbound_event \
         (endpoint_id, external_id, state, tenant_id, routed_by, headers, body, detail) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) \
         ON CONFLICT (endpoint_id, external_id) DO NOTHING RETURNING id",
    )
    .bind(&endpoint.id)
    .bind(&verified.event_id)
    .bind(if routed.is_some() {
        "queued"
    } else {
        "unrouted"
    })
    .bind(routed.as_ref().map(|(tenant, _)| tenant))
    .bind(routed.as_ref().map(|(_, rule)| rule))
    .bind(serde_json::Value::Object(kept))
    .bind(body)
    .bind(&verified.detail)
    .fetch_optional(&mut *tx)
    .await?;

    if let (Some(_), Some(cap)) = (inserted, cap) {
        // Counts at most one past `cap`, so a full queue costs one bounded index scan.
        // Only a new event is refused: a duplicate at the cap is still acknowledged
        // and may get its missing job back.
        let queued: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM (SELECT 1 FROM inbound_event \
             WHERE endpoint_id = $1 AND state = 'queued' LIMIT $2) q",
        )
        .bind(&endpoint.id)
        .bind(cap + 1)
        .fetch_one(&mut *tx)
        .await?;
        if queued > cap {
            return Err(Refused::Limited);
        }
    }

    // The event to give a job: the new one, or a duplicate that is still
    // `queued` and whose job is gone. A plain duplicate has nothing to do.
    let pending = match inserted {
        Some(id) => routed.map(|(tenant, _)| (id, tenant)),
        None => {
            // Locked first, then checked: the job test must see what a concurrent
            // redelivery committed while this one waited for the lock.
            let existing = sqlx::query(
                "SELECT id, tenant_id, job_id FROM inbound_event \
                 WHERE endpoint_id = $1 AND external_id = $2 AND state = 'queued' FOR UPDATE",
            )
            .bind(&endpoint.id)
            .bind(&verified.event_id)
            .fetch_optional(&mut *tx)
            .await?;
            match existing {
                Some(row) if !job_alive(&mut tx, row.try_get("job_id")?).await? => {
                    Some((row.try_get("id")?, row.try_get("tenant_id")?))
                }
                _ => None,
            }
        }
    };
    if let Some((event, tenant)) = pending {
        let job = enqueue_for_tenant(
            &mut *tx,
            tenant,
            &endpoint.spec.plugin_name,
            QUEUE,
            &serde_json::json!({ "event": event }),
        )
        .await?;
        sqlx::query("UPDATE inbound_event SET job_id = $2 WHERE id = $1")
            .bind(event)
            .bind(job)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    Ok(())
}

/// Whether `job` is still in the queue, in any status: a dead lettered job
/// counts, since redelivery must not run an event a second time while the
/// first attempt is kept for inspection.
async fn job_alive(tx: &mut sqlx::PgConnection, job: Option<i64>) -> Result<bool, sqlx::Error> {
    let Some(job) = job else { return Ok(false) };
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM plugin_queue WHERE id = $1)")
        .bind(job)
        .fetch_one(tx)
        .await
}
