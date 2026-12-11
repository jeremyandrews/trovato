//! Webhooks plugin for Trovato.
//!
//! When an item, a comment or a user is created, updated or deleted, every
//! active endpoint in the `webhook` table that lists that event receives one
//! signed JSON POST.
//!
//! # Flow
//!
//! 1. The nine write taps (`tap_item_insert`, `tap_comment_update`,
//!    `tap_user_delete` and the rest) name the event (`item.insert`,
//!    `comment.update`, `user.delete`, ...), read the active endpoints in one
//!    query, and push one queue job per endpoint that subscribes to it. With no
//!    subscriber they push nothing. Nothing is ever sent from the request.
//! 2. `tap_queue_worker` drains a job from the plugin queue: it loads the
//!    endpoint (gone or inactive: done, nothing sent), POSTs the body with a
//!    10 second timeout and records the outcome in `webhook_delivery`.
//! 3. `tap_cron` deletes delivery rows older than 30 days, at most 1000 per run.
//!
//! # The request
//!
//! The body is deliberately small and carries no field values and no account
//! detail; a receiver that wants the entity fetches it through the API with its
//! own credentials:
//!
//! ```json
//! {"event": "item.insert", "delivery": "<uuid>", "timestamp": 1760000000,
//!  "entity": {"type": "item", "id": "<uuid>", "content_type": "page"}}
//! ```
//!
//! `content_type` is present for items only. The headers are `Content-Type:
//! application/json`, `User-Agent: Trovato-Webhooks`, `X-Trovato-Event`,
//! `X-Trovato-Delivery`, `X-Trovato-Timestamp` (unix seconds at the send) and
//! `X-Trovato-Signature: sha256=<hex>`, the HMAC-SHA256 of
//! `<X-Trovato-Timestamp>.<raw body>` keyed by the endpoint secret. A receiver
//! recomputes it over the exact bytes it read and compares in constant time.
//!
//! # Outcomes
//!
//! - 2xx: sent.
//! - 408, 429, 5xx, a timeout or a network error: retried by the queue with its
//!   backoff, up to its attempt limit. The same delivery id is sent again.
//! - Any other status, an address the kernel refuses (private addresses need
//!   `PLUGIN_HTTP_PRIVATE_ALLOW`) or an endpoint without a secret: the job goes
//!   straight to the dead letter list with the reason.
//!
//! The row in `webhook_delivery` is created on the first attempt and updated on
//! each. It holds the status code, the first 1 KiB of the response, the attempts,
//! a `status` (`retrying`, `sent`, `failed`) and `duration_ms`. For a refusal or
//! a network error, where there is no response, `response` holds the reason.
//! Neither the secret nor the signature is stored or logged.

use serde_json::{Value, json};
use trovato_sdk::host::{self, db};
use trovato_sdk::types::{HttpRequest, MenuDefinition, PermissionDefinition};
use trovato_sdk::{QueueError, plugin_tap, plugin_tap_result};

/// This plugin's name, for the log trail.
const PLUGIN: &str = "trovato_webhooks";

/// The logical queue every delivery job goes through.
const QUEUE_NAME: &str = "webhook_delivery";

/// How long one POST may take, in milliseconds.
const TIMEOUT_MS: u32 = 10_000;

/// How much of a response body is kept.
const RESPONSE_KEEP: usize = 1024;

/// Delivery rows older than this are deleted by `tap_cron`.
const RETENTION_SECS: i64 = 30 * 86_400;

/// The most rows one `tap_cron` run deletes.
const PRUNE_BATCH: usize = 1000;

/// Seconds before the first retry; doubles per attempt, capped at one hour.
/// Mirrors the queue's own backoff, and is only what `next_retry` shows.
const BACKOFF_BASE_SECS: i64 = 60;

#[plugin_tap]
pub fn tap_perm() -> Vec<PermissionDefinition> {
    vec![PermissionDefinition::new(
        "administer webhooks",
        "Administer webhooks",
    )]
}

#[plugin_tap]
pub fn tap_menu() -> Vec<MenuDefinition> {
    vec![
        MenuDefinition::new("/admin/config/webhooks", "Webhooks")
            .permission("administer webhooks")
            .parent("/admin/config"),
    ]
}

/// Declare the delivery queue. Concurrency 2: one job is one HTTP call to a
/// third party, and a slow receiver should not hold every other endpoint back.
#[plugin_tap]
pub fn tap_queue_info() -> Value {
    json!([{ "name": QUEUE_NAME, "concurrency": 2 }])
}

#[plugin_tap]
pub fn tap_item_insert(item: Value) -> Value {
    item_event("item.insert", &item)
}

#[plugin_tap]
pub fn tap_item_update(item: Value) -> Value {
    item_event("item.update", &item)
}

#[plugin_tap]
pub fn tap_item_delete(item: Value) -> Value {
    item_event("item.delete", &item)
}

#[plugin_tap]
pub fn tap_comment_insert(comment: Value) -> Value {
    entity_event("comment.insert", "comment", &comment["id"], None)
}

#[plugin_tap]
pub fn tap_comment_update(comment: Value) -> Value {
    entity_event("comment.update", "comment", &comment["id"], None)
}

#[plugin_tap]
pub fn tap_comment_delete(comment: Value) -> Value {
    entity_event("comment.delete", "comment", &comment["id"], None)
}

/// `tap_user_register` is the user's creation: the event is `user.insert`.
#[plugin_tap]
pub fn tap_user_register(user: Value) -> Value {
    entity_event("user.insert", "user", &user["user_id"], None)
}

#[plugin_tap]
pub fn tap_user_update(user: Value) -> Value {
    entity_event("user.update", "user", &user["user_id"], None)
}

#[plugin_tap]
pub fn tap_user_delete(user: Value) -> Value {
    entity_event("user.delete", "user", &user["user_id"], None)
}

fn item_event(event: &str, item: &Value) -> Value {
    entity_event(event, "item", &item["id"], item["type"].as_str())
}

/// Queue one job per active endpoint subscribed to `event`.
fn entity_event(event: &str, kind: &str, id: &Value, content_type: Option<&str>) -> Value {
    let Some(id) = id.as_str() else {
        return json!({ "queued": 0, "reason": "no entity id" });
    };
    let endpoints = match active_endpoints() {
        Ok(endpoints) => endpoints,
        Err(code) => {
            host::log(
                "error",
                PLUGIN,
                &format!("could not read the endpoints for {event}: {code}"),
            );
            return json!({ "queued": 0, "reason": "endpoint read failed" });
        }
    };
    let mut queued = 0;
    for endpoint in endpoints.iter().filter(|e| e.subscribes(event)) {
        let mut entity = json!({ "type": kind, "id": id });
        if let Some(content_type) = content_type {
            entity["content_type"] = json!(content_type);
        }
        let payload = json!({
            "event": event,
            "delivery": new_delivery_id(),
            "timestamp": now(),
            "entity": entity,
        });
        let job = json!({ "webhook_id": endpoint.id, "event": event, "payload": payload });
        match host::queue_push(QUEUE_NAME, &job) {
            Ok(()) => queued += 1,
            Err(code) => host::log(
                "error",
                PLUGIN,
                &format!(
                    "could not queue {event} for endpoint {}: {code}",
                    endpoint.id
                ),
            ),
        }
    }
    json!({ "queued": queued })
}

/// An endpoint, as far as the taps need it.
struct Endpoint {
    id: String,
    url: String,
    secret: String,
    events: Vec<String>,
}

impl Endpoint {
    fn subscribes(&self, event: &str) -> bool {
        self.events.iter().any(|e| e == event)
    }
}

/// Every active endpoint: one query on `webhook`.
///
/// Filtering by id or by event happens here, not in SQL: the structured `db`
/// binds a string as text, which a `uuid` column will not compare with, and it
/// has no JSON containment test.
fn active_endpoints() -> Result<Vec<Endpoint>, i32> {
    let rows = db::select(&json!({
        "table": "webhook",
        "columns": ["id", "url", "secret", "events"],
        "where": { "active": true },
        "limit": 1000,
    }))?;
    Ok(rows
        .iter()
        .filter_map(|row| {
            Some(Endpoint {
                id: row["id"].as_str()?.to_string(),
                url: row["url"].as_str()?.to_string(),
                secret: row["secret"].as_str().unwrap_or_default().to_string(),
                events: row["events"]
                    .as_array()
                    .map(|events| {
                        events
                            .iter()
                            .filter_map(|e| e.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default(),
            })
        })
        .collect())
}

/// Unix seconds now.
fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

/// A random version 4 UUID, from the host's random source.
fn new_delivery_id() -> String {
    let hex = host::crypto_random_bytes(16).unwrap_or_else(|_| format!("{:032x}", now()));
    format_uuid(&hex)
}

/// Lay 32 hex digits out as a version 4 UUID.
fn format_uuid(hex: &str) -> String {
    let mut digits: Vec<char> = hex.chars().chain(std::iter::repeat('0')).take(32).collect();
    digits[12] = '4';
    digits[16] = match digits[16] {
        '0' | '4' | '8' | 'c' => '8',
        '1' | '5' | '9' | 'd' => '9',
        '2' | '6' | 'a' | 'e' => 'a',
        _ => 'b',
    };
    let flat: String = digits.into_iter().collect();
    format!(
        "{}-{}-{}-{}-{}",
        &flat[0..8],
        &flat[8..12],
        &flat[12..16],
        &flat[16..20],
        &flat[20..32]
    )
}

/// What one attempt came to.
enum Outcome {
    /// A 2xx.
    Sent(u16, String),
    /// Worth another attempt: the reason, and the status when there was one.
    Retry(String, Option<u16>, String),
    /// Another attempt cannot help.
    Permanent(String, Option<u16>, String),
}

/// Classify a response status.
fn classify(status: u16, body: &str) -> Outcome {
    let kept = truncate(body, RESPONSE_KEEP);
    match status {
        200..=299 => Outcome::Sent(status, kept),
        408 | 429 | 500..=599 => Outcome::Retry(format!("status {status}"), Some(status), kept),
        _ => Outcome::Permanent(format!("status {status}"), Some(status), kept),
    }
}

/// The first `max` bytes of `text`, cut at a character boundary.
fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_string();
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// Deliver one job.
#[plugin_tap_result]
pub fn tap_queue_worker(job: Value) -> Result<Value, String> {
    let (Some(webhook_id), Some(event)) = (job["webhook_id"].as_str(), job["event"].as_str())
    else {
        return Err(QueueError::permanent("job names no endpoint or event"));
    };
    let payload = &job["payload"];
    let Some(delivery) = payload["delivery"].as_str() else {
        return Err(QueueError::permanent("job carries no delivery id"));
    };

    let endpoint = match active_endpoints() {
        Ok(endpoints) => endpoints.into_iter().find(|e| e.id == webhook_id),
        Err(code) => {
            return Err(QueueError::retry(format!(
                "could not read endpoints: {code}"
            )));
        }
    };
    let Some(endpoint) = endpoint else {
        return Ok(json!({ "status": "skipped", "reason": "endpoint gone or inactive" }));
    };

    let attempts = begin_attempt(delivery, webhook_id, event, payload)
        .map_err(|code| QueueError::retry(format!("could not record the attempt: {code}")))?;

    let started = std::time::Instant::now();
    let outcome = send(&endpoint, event, delivery, payload);
    let duration_ms = started.elapsed().as_millis() as i64;

    let (status, status_code, response, result) = match outcome {
        Outcome::Sent(code, body) => ("sent", Some(code), body, Ok(json!({ "status": "sent" }))),
        Outcome::Retry(reason, code, body) => {
            let shown = if body.is_empty() {
                reason.clone()
            } else {
                body
            };
            ("retrying", code, shown, Err(QueueError::retry(reason)))
        }
        Outcome::Permanent(reason, code, body) => {
            let shown = if body.is_empty() {
                reason.clone()
            } else {
                body
            };
            ("failed", code, shown, Err(QueueError::permanent(reason)))
        }
    };
    if let Err(code) = finish_attempt(
        delivery,
        status,
        status_code,
        &response,
        duration_ms,
        attempts,
    ) {
        host::log(
            "error",
            PLUGIN,
            &format!("could not record the outcome of delivery {delivery}: {code}"),
        );
    }
    result
}

/// Sign and POST the body.
fn send(endpoint: &Endpoint, event: &str, delivery: &str, payload: &Value) -> Outcome {
    if endpoint.secret.is_empty() {
        return Outcome::Permanent("endpoint has no secret".to_string(), None, String::new());
    }
    let body = payload.to_string();
    let timestamp = now().to_string();
    let signature = match host::crypto_hmac_sha256(&endpoint.secret, &format!("{timestamp}.{body}"))
    {
        Ok(signature) => signature,
        Err(code) => {
            return Outcome::Retry(format!("could not sign: {code}"), None, String::new());
        }
    };
    let mut request = HttpRequest::get(endpoint.url.clone());
    request.method = "POST".to_string();
    request.body = Some(body);
    request.timeout_ms = Some(TIMEOUT_MS);
    for (name, value) in [
        ("Content-Type", "application/json".to_string()),
        ("User-Agent", "Trovato-Webhooks".to_string()),
        ("X-Trovato-Event", event.to_string()),
        ("X-Trovato-Delivery", delivery.to_string()),
        ("X-Trovato-Timestamp", timestamp),
        ("X-Trovato-Signature", format!("sha256={signature}")),
    ] {
        request.headers.insert(name.to_string(), value);
    }
    match host::http_request(&request) {
        Ok(response) => classify(response.status, &response.body),
        Err(code) => match code {
            trovato_sdk::host_errors::ERR_HTTP_INVALID_URL => Outcome::Permanent(
                "address refused or invalid".to_string(),
                None,
                String::new(),
            ),
            trovato_sdk::host_errors::ERR_HTTP_TIMEOUT => {
                Outcome::Retry("timeout".to_string(), None, String::new())
            }
            other => Outcome::Retry(format!("network error {other}"), None, String::new()),
        },
    }
}

/// Create the delivery row on the first attempt, count the attempt on each.
/// Returns the attempt number.
fn begin_attempt(
    delivery: &str,
    webhook_id: &str,
    event: &str,
    payload: &Value,
) -> Result<i64, i32> {
    let existing = db::select(&json!({
        "table": "webhook_delivery",
        "columns": ["attempts"],
        "where": { "id": delivery },
        "limit": 1,
    }))?;
    match existing.first() {
        Some(row) => {
            let attempts = row["attempts"].as_i64().unwrap_or(0) + 1;
            db::update(
                "webhook_delivery",
                &json!({ "attempts": attempts, "status": "retrying" }),
                &json!({ "id": delivery }),
            )?;
            Ok(attempts)
        }
        None => {
            db::insert(
                "webhook_delivery",
                &json!({
                    "id": delivery,
                    "webhook_id": webhook_id,
                    "event": event,
                    "payload": payload.to_string(),
                    "attempts": 1,
                    "status": "retrying",
                    "created": now(),
                }),
            )?;
            Ok(1)
        }
    }
}

/// Record how the attempt ended.
fn finish_attempt(
    delivery: &str,
    status: &str,
    status_code: Option<u16>,
    response: &str,
    duration_ms: i64,
    attempts: i64,
) -> Result<(), i32> {
    let mut data = json!({
        "status": status,
        "response": response,
        "duration_ms": duration_ms,
    });
    if let Some(code) = status_code {
        data["status_code"] = json!(code);
    }
    if status == "retrying" {
        let wait = (BACKOFF_BASE_SECS << (attempts - 1).clamp(0, 6)).min(3600);
        data["next_retry"] = json!(now() + wait);
    }
    db::update("webhook_delivery", &data, &json!({ "id": delivery }))?;
    Ok(())
}

/// Delete delivery rows past their retention, at most [`PRUNE_BATCH`] a run.
#[plugin_tap]
pub fn tap_cron(_input: Value) -> Value {
    let cutoff = now() - RETENTION_SECS;
    let old = match db::select(&json!({
        "table": "webhook_delivery",
        "columns": ["id", "created"],
        "order": [{ "column": "created", "direction": "asc" }],
        "limit": PRUNE_BATCH,
    })) {
        Ok(rows) => rows,
        Err(code) => {
            host::log("error", PLUGIN, &format!("retention read failed: {code}"));
            return json!({ "deleted": 0 });
        }
    };
    let ids: Vec<&str> = old
        .iter()
        .filter(|row| {
            row["created"]
                .as_i64()
                .is_some_and(|created| created < cutoff)
        })
        .filter_map(|row| row["id"].as_str())
        .collect();
    if ids.is_empty() {
        return json!({ "deleted": 0 });
    }
    match db::delete(
        "webhook_delivery",
        &json!([{ "field": "id", "op": "in", "value": ids }]),
    ) {
        Ok(deleted) => json!({ "deleted": deleted }),
        Err(code) => {
            host::log("error", PLUGIN, &format!("retention delete failed: {code}"));
            json!({ "deleted": 0 })
        }
    }
}

#[cfg(test)]
// Tests are allowed to use unwrap/expect freely.
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    #[test]
    fn perm_returns_one_permission() {
        let perms = __inner_tap_perm();
        assert_eq!(perms.len(), 1);
        assert_eq!(perms[0].name, "administer webhooks");
    }

    #[test]
    fn menu_returns_one_route() {
        let menus = __inner_tap_menu();
        assert_eq!(menus.len(), 1);
        assert_eq!(menus[0].path, "/admin/config/webhooks");
    }

    #[test]
    fn statuses_are_classified() {
        assert!(matches!(classify(204, ""), Outcome::Sent(204, _)));
        for status in [408, 429, 500, 502, 503] {
            assert!(
                matches!(classify(status, ""), Outcome::Retry(..)),
                "{status}"
            );
        }
        for status in [301, 400, 401, 404, 410] {
            assert!(
                matches!(classify(status, ""), Outcome::Permanent(..)),
                "{status}"
            );
        }
    }

    #[test]
    fn responses_are_cut_on_a_character_boundary() {
        let text = "é".repeat(1000);
        let kept = truncate(&text, RESPONSE_KEEP);
        assert!(kept.len() <= RESPONSE_KEEP);
        assert!(kept.chars().all(|c| c == 'é'));
    }

    #[test]
    fn delivery_ids_are_version_4_uuids() {
        let id = format_uuid("ffffffffffffffffffffffffffffffff");
        assert_eq!(id, "ffffffff-ffff-4fff-bfff-ffffffffffff");
        assert_eq!(id.len(), 36);
    }

    #[test]
    fn an_endpoint_subscribes_to_the_events_it_lists() {
        let endpoint = Endpoint {
            id: String::new(),
            url: String::new(),
            secret: String::new(),
            events: vec!["item.insert".to_string()],
        };
        assert!(endpoint.subscribes("item.insert"));
        assert!(!endpoint.subscribes("item.update"));
    }
}
