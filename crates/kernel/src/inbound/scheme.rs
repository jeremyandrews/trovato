//! Verification schemes: how an endpoint proves a request came from its
//! provider and where the event's id lives.
//!
//! A scheme sees the endpoint, the request headers and the raw body, and
//! returns the verified event id with a detail document stored on the event,
//! or a refusal. Adding a scheme is one more entry in `SCHEMES`: the route,
//! the tables and the transaction do not change.

use axum::http::HeaderMap;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

use super::endpoint::{Endpoint, valid_path};

/// A request a scheme accepted.
pub struct Verified {
    /// The id the event is stored under, once per endpoint.
    pub event_id: String,
    /// What the scheme learned, stored on the event.
    pub detail: serde_json::Value,
}

/// Why a scheme did not accept a request.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Unsigned, badly signed, or no event id: answered 400.
    Rejected,
    /// The operator's side is broken (a missing key): answered 503.
    Unavailable,
}

/// Reads an environment variable; a parameter so tests need no process environment.
pub type Env<'a> = &'a dyn Fn(&str) -> Option<String>;

/// One way of proving a request came from its provider.
pub trait Scheme: Sync {
    /// The name an endpoint gives as its `scheme`.
    fn name(&self) -> &'static str;

    /// Whether `options` are acceptable, checked when an endpoint is created.
    fn validate_options(&self, options: &serde_json::Value) -> Result<(), String>;

    /// Verify `body` against `headers`. The event id comes only from what the
    /// scheme verified, never from an unsigned header.
    fn verify(
        &self,
        endpoint: &Endpoint,
        headers: &HeaderMap,
        body: &[u8],
        env: Env<'_>,
    ) -> Result<Verified, Refusal>;

    /// The most events this endpoint may have queued at once, for a scheme
    /// that verifies nothing and so cannot tell a provider from a flood.
    fn queued_cap(&self, _endpoint: &Endpoint) -> Option<i64> {
        None
    }
}

static SCHEMES: [&dyn Scheme; 2] = [&Unsigned, &HmacSha256Header];

/// The scheme registered under `name`.
pub fn lookup(name: &str) -> Option<&'static dyn Scheme> {
    SCHEMES.iter().copied().find(|s| s.name() == name)
}

const DEFAULT_QUEUED_CAP: i64 = 1_000;
const MAX_EVENT_ID_LEN: usize = 255;
/// Bounds the count a full queue costs per request.
const MAX_QUEUED_CAP: i64 = 100_000;

/// `none`: for senders that cannot sign and plugins that verify themselves.
/// The event id is the SHA-256 hex of the raw body, never anything the sender
/// supplies, so two identical bodies are one event. Option `queued_cap`
/// (default 1,000) bounds the events queued at once.
struct Unsigned;

impl Scheme for Unsigned {
    fn name(&self) -> &'static str {
        "none"
    }

    fn validate_options(&self, options: &serde_json::Value) -> Result<(), String> {
        match options.get("queued_cap") {
            None => Ok(()),
            Some(cap)
                if cap
                    .as_i64()
                    .is_some_and(|n| (1..=MAX_QUEUED_CAP).contains(&n)) =>
            {
                Ok(())
            }
            Some(_) => Err(format!("queued_cap must be between 1 and {MAX_QUEUED_CAP}")),
        }
    }

    fn verify(
        &self,
        _: &Endpoint,
        _: &HeaderMap,
        body: &[u8],
        _: Env<'_>,
    ) -> Result<Verified, Refusal> {
        Ok(Verified {
            event_id: hex::encode(Sha256::digest(body)),
            detail: serde_json::json!({ "scheme": "none" }),
        })
    }

    fn queued_cap(&self, endpoint: &Endpoint) -> Option<i64> {
        Some(
            endpoint
                .spec
                .options
                .get("queued_cap")
                .and_then(|n| n.as_i64())
                .unwrap_or(DEFAULT_QUEUED_CAP),
        )
    }
}

/// `hmac-sha256-header`: the hex HMAC-SHA-256 of the raw body under an
/// operator key, in the header named by option `header` (a `sha256=` prefix is
/// accepted). Option `key_env` names the environment variable holding the key
/// and must match `TROVATO_INBOUND_[A-Z0-9_]+`, so an endpoint can never read
/// `DATABASE_URL`. Option `event_id_path` is a dotted JSON path into the signed
/// body, such as `id`: the event id is never read from an unsigned header, so a
/// replayed body cannot dodge deduplication with a new id.
struct HmacSha256Header;

fn valid_key_env(name: &str) -> bool {
    name.strip_prefix("TROVATO_INBOUND_").is_some_and(|rest| {
        !rest.is_empty()
            && rest
                .bytes()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
    })
}

fn option<'a>(options: &'a serde_json::Value, key: &str) -> Option<&'a str> {
    options.get(key).and_then(|v| v.as_str())
}

impl Scheme for HmacSha256Header {
    fn name(&self) -> &'static str {
        "hmac-sha256-header"
    }

    fn validate_options(&self, options: &serde_json::Value) -> Result<(), String> {
        if !option(options, "key_env").is_some_and(valid_key_env) {
            return Err("key_env must match ^TROVATO_INBOUND_[A-Z0-9_]+$".into());
        }
        let header = option(options, "header").unwrap_or_default();
        if axum::http::HeaderName::from_bytes(header.as_bytes()).is_err()
            || header.bytes().any(|b| b.is_ascii_uppercase())
        {
            return Err("header must be a lowercase header name".into());
        }
        if !option(options, "event_id_path").is_some_and(valid_path) {
            return Err("event_id_path must be a dotted JSON path".into());
        }
        Ok(())
    }

    fn verify(
        &self,
        endpoint: &Endpoint,
        headers: &HeaderMap,
        body: &[u8],
        env: Env<'_>,
    ) -> Result<Verified, Refusal> {
        let options = &endpoint.spec.options;
        let (Some(key_env), Some(header), Some(path)) = (
            option(options, "key_env"),
            option(options, "header"),
            option(options, "event_id_path"),
        ) else {
            return Err(Refusal::Unavailable);
        };
        let Some(key) = env(key_env).filter(|key| !key.is_empty()) else {
            tracing::error!(key_env, "inbound signing key variable is not set or empty");
            return Err(Refusal::Unavailable);
        };
        let given = headers
            .get(header)
            .and_then(|v| v.to_str().ok())
            .map(|v| v.strip_prefix("sha256=").unwrap_or(v))
            .and_then(|v| hex::decode(v).ok())
            .ok_or(Refusal::Rejected)?;
        let mut mac =
            Hmac::<Sha256>::new_from_slice(key.as_bytes()).map_err(|_| Refusal::Unavailable)?;
        mac.update(body);
        // `verify_slice` compares in constant time.
        mac.verify_slice(&given).map_err(|_| Refusal::Rejected)?;
        let event_id = json_path(
            &serde_json::from_slice(body).map_err(|_| Refusal::Rejected)?,
            path,
        )
        .filter(|id| !id.is_empty() && id.len() <= MAX_EVENT_ID_LEN)
        .ok_or(Refusal::Rejected)?;
        Ok(Verified {
            event_id,
            detail: serde_json::json!({ "scheme": self.name(), "header": header }),
        })
    }
}

/// The string or integer at dotted `path` in `value`, as text. A string holding NUL
/// is no id: PostgreSQL text cannot store it.
pub fn json_path(value: &serde_json::Value, path: &str) -> Option<String> {
    let found = path.split('.').try_fold(value, |v, key| v.get(key))?;
    match found {
        serde_json::Value::String(s) if !s.contains('\0') => Some(s.clone()),
        serde_json::Value::Number(n) if n.is_i64() || n.is_u64() => Some(n.to_string()),
        _ => None,
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)] // tests
mod tests {
    use super::*;
    use crate::inbound::endpoint::Spec;
    use serde_json::json;

    const KEY_ENV: &str = "TROVATO_INBOUND_UNIT";

    fn endpoint(scheme: &str, options: serde_json::Value) -> Endpoint {
        Endpoint {
            id: "e".into(),
            enabled: true,
            spec: Spec {
                plugin_name: "p".into(),
                scheme: scheme.into(),
                options,
                keep_headers: vec![],
                tenant: Some(uuid::Uuid::nil()),
                rules: vec![],
            },
        }
    }

    fn hmac_endpoint() -> Endpoint {
        endpoint(
            "hmac-sha256-header",
            json!({ "key_env": KEY_ENV, "header": "x-sig", "event_id_path": "id" }),
        )
    }

    fn sign(key: &str, body: &[u8]) -> String {
        let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("any key length");
        mac.update(body);
        hex::encode(mac.finalize().into_bytes())
    }

    fn verify(
        headers: &[(&str, String)],
        body: &[u8],
        key: Option<&str>,
    ) -> Result<Verified, Refusal> {
        let headers = headers
            .iter()
            .map(|(k, v)| (k.parse().expect("name"), v.parse().expect("value")))
            .collect();
        let env = |name: &str| key.filter(|_| name == KEY_ENV).map(str::to_string);
        HmacSha256Header.verify(&hmac_endpoint(), &headers, body, &env)
    }

    #[test]
    fn none_takes_its_event_id_from_the_body_hash_alone() {
        let ep = endpoint("none", json!({}));
        let body = br#"{"id":"evt_1"}"#;
        let id = |b: &[u8]| {
            Unsigned
                .verify(&ep, &HeaderMap::new(), b, &|_| None)
                .map(|v| v.event_id)
        };
        assert_eq!(id(body), Ok(hex::encode(Sha256::digest(body))));
        assert_ne!(id(body), id(br#"{"id":"evt_1","x":1}"#));
    }

    #[test]
    fn hmac_takes_the_event_id_from_the_signed_body_and_accepts_a_prefix() {
        let body = br#"{"id":"evt_9"}"#;
        let sig = sign("k", body);
        for header in [sig.clone(), format!("sha256={sig}")] {
            let ok = verify(&[("x-sig", header)], body, Some("k")).map(|v| v.event_id);
            assert_eq!(ok, Ok("evt_9".to_string()));
        }
    }

    #[test]
    fn hmac_refusals() {
        let body = br#"{"id":"evt_9"}"#;
        let good = sign("k", body);
        let cases = [
            ("no header", vec![], Some("k"), Refusal::Rejected),
            (
                "not hex",
                vec![("x-sig", "zz".into())],
                Some("k"),
                Refusal::Rejected,
            ),
            (
                "wrong key",
                vec![("x-sig", sign("old", body))],
                Some("k"),
                Refusal::Rejected,
            ),
            (
                "altered body",
                vec![("x-sig", sign("k", b"{}"))],
                Some("k"),
                Refusal::Rejected,
            ),
            (
                "key unset",
                vec![("x-sig", good.clone())],
                None,
                Refusal::Unavailable,
            ),
        ];
        for (name, headers, key, want) in cases {
            assert_eq!(verify(&headers, body, key).err(), Some(want), "{name}");
        }
        // Signed, but no id to deduplicate on.
        let no_id = br#"{"other":1}"#;
        let sig = sign("k", no_id);
        assert_eq!(
            verify(&[("x-sig", sig)], no_id, Some("k")).err(),
            Some(Refusal::Rejected)
        );
    }

    #[test]
    fn an_empty_key_verifies_nothing() {
        let body = br#"{"id":"evt_9"}"#;
        let forged = verify(&[("x-sig", sign("", body))], body, Some(""));
        assert_eq!(forged.err(), Some(Refusal::Unavailable));
    }

    #[test]
    fn options_are_checked_at_creation() {
        let ok = json!({ "key_env": KEY_ENV, "header": "x-sig", "event_id_path": "data.id" });
        assert!(HmacSha256Header.validate_options(&ok).is_ok());
        for (field, bad) in [
            ("key_env", "DATABASE_URL"),
            ("key_env", "TROVATO_INBOUND_"),
            ("key_env", "TROVATO_INBOUND_lower"),
            ("header", "X-Sig"),
            ("event_id_path", "a[0]"),
        ] {
            let mut options = ok.clone();
            options[field] = json!(bad);
            assert!(
                HmacSha256Header.validate_options(&options).is_err(),
                "{field}={bad}"
            );
        }
        assert!(
            Unsigned
                .validate_options(&json!({ "queued_cap": 0 }))
                .is_err()
        );
    }
}
