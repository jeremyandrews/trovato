//! The `geo.geocode` slot (B320, `docs/design/slots.md`).
//!
//! [`GeoService`] is the one way anything in the kernel, or a plugin through
//! the `geo` host interface, turns an address into coordinates. It holds the
//! providers the operator chose (`SLOT_GEO_GEOCODE`), tries them in order, and
//! puts three things between a caller and a vendor:
//!
//! - **A cache** (`geocode_cache`). The key is a hash of the normalised address,
//!   the country bias and the language; a `found` answer lives
//!   `GEOCODE_CACHE_DAYS` (30), a `not_found` one day. Failures are never
//!   cached. A repeated lookup never reaches the vendor while its row lives.
//! - **A pace**. A provider may declare a minimum interval between calls in its
//!   manifest (`[slots.min_interval_ms]`). Calls to one provider on this server
//!   go one at a time through a gate: the holder re-reads the cache (so a second
//!   lookup of an address that is in flight waits, then is answered from the
//!   cache), waits out the interval since the previous call started, calls the
//!   provider and caches the answer before the next caller enters. A call that
//!   would have to wait longer than [`MAX_PACE_WAIT`] for the gate or the
//!   interval is a temporary failure for that provider, so a burst of lookups
//!   degrades to fewer points, never to a stuck save.
//! - **The chain rule**. Geocoding is idempotent, so a provider's `temporary`
//!   answer, a trap, a timeout or unreadable output all fall over to the next
//!   provider. `found` and `not_found` end the chain, and so does `permanent`
//!   (the request itself is refused).
//!
//! The built in provider answers "not available": with only it chosen, every
//! lookup is [`GeocodeResponse::Unavailable`] and nothing is cached or sent
//! anywhere. A lookup never fails: every outcome, including a broken database,
//! is an answer the caller can leave a point empty for.
//!
//! **Privacy.** The address leaves the site for the vendor of the provider the
//! operator chose. It is never logged here, and the cache keeps its hash, not
//! the address.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use sqlx::PgPool;
use trovato_sdk::types::{
    GEOCODE_ADDRESS_MAX_CHARS, GEOCODE_REQUEST_VERSION, GeocodeRequest, GeocodeResponse,
};

use crate::slots::{self, Provider, Step};
use crate::tap::{DispatchOutcome, RequestServices, RequestState, TapDispatcher};

/// How long a `not_found` answer is cached.
pub const NOT_FOUND_TTL_SECS: i64 = 86_400;

/// The longest a lookup waits for a provider's turn before it gives up on that
/// provider. Well inside the time a tap that called us may run.
pub const MAX_PACE_WAIT: Duration = Duration::from_secs(2);

/// Most expired rows one sweep deletes, so a save never waits for a backlog.
const SWEEP_BATCH: i64 = 200;

/// Longest label kept from a provider, in characters.
const MAX_LABEL_CHARS: usize = 512;

/// One provider in the chain, with the pause its manifest asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeoProvider {
    /// The operator's choice.
    pub provider: Provider,
    /// The least time between two calls to it on this server.
    pub min_interval: Duration,
}

/// Why one provider did not answer.
#[derive(Debug)]
struct Failed {
    /// The request is refused outright; no other provider is asked.
    stop: bool,
    message: String,
}

/// The geocoding service. Build one at startup and share it.
pub struct GeoService {
    db: PgPool,
    providers: Vec<GeoProvider>,
    dispatcher: Arc<TapDispatcher>,
    services: RequestServices,
    cache_days: u32,
    /// Per provider, a gate holding when its last call started.
    pace: std::sync::Mutex<HashMap<String, Arc<tokio::sync::Mutex<Option<Instant>>>>>,
    writes: AtomicU64,
}

impl GeoService {
    /// A service over `providers` (first choice first). `services` is the
    /// background services template a plugin provider's host calls run with.
    pub fn new(
        db: PgPool,
        providers: Vec<GeoProvider>,
        dispatcher: Arc<TapDispatcher>,
        services: RequestServices,
        cache_days: u32,
    ) -> Self {
        Self {
            db,
            providers,
            dispatcher,
            services,
            cache_days: cache_days.max(1),
            pace: std::sync::Mutex::new(HashMap::new()),
            writes: AtomicU64::new(0),
        }
    }

    /// Whether any plugin provider is chosen (otherwise every lookup is
    /// [`GeocodeResponse::Unavailable`]).
    pub fn has_plugin_provider(&self) -> bool {
        self.providers
            .iter()
            .any(|p| matches!(p.provider, Provider::Plugin(_)))
    }

    /// Geocode one address. Never fails: see the module docs.
    pub async fn lookup(&self, request: &GeocodeRequest) -> GeocodeResponse {
        let normal = match normalise(request) {
            Ok(n) => n,
            Err(message) => return GeocodeResponse::Permanent { message },
        };
        if !self.has_plugin_provider() {
            return GeocodeResponse::Unavailable;
        }
        let key = cache_key(&normal);
        if let Some(hit) = self.cache_get(&key).await {
            return hit;
        }
        let ask = GeocodeRequest {
            v: GEOCODE_REQUEST_VERSION,
            address: normal.address.clone(),
            country: normal.country.clone(),
            language: normal.language.clone(),
        };
        let input = match serde_json::to_string(&ask) {
            Ok(i) => i,
            Err(e) => {
                return GeocodeResponse::Permanent {
                    message: format!("cannot encode the request: {e}"),
                };
            }
        };
        let result = slots::run_chain(&self.providers, |p| {
            let input = &input;
            let key = &key;
            async move {
                let Provider::Plugin(name) = &p.provider else {
                    // The built in provider answers "not available".
                    return Step::FallOver(Failed {
                        stop: false,
                        message: "not available".into(),
                    });
                };
                match self
                    .ask_plugin(name, &p.provider.label(), p.min_interval, input, key)
                    .await
                {
                    Ok(answer) => Step::Done(answer),
                    Err(f) if f.stop => Step::Stop(f),
                    Err(f) => Step::FallOver(f),
                }
            }
        })
        .await;
        match result {
            Some(Ok(answer)) => answer,
            Some(Err(f)) if f.stop => GeocodeResponse::Permanent { message: f.message },
            // A plugin provider is chosen (the built in only case returned
            // above) and the chain ran out: the failure was temporary.
            Some(Err(f)) => GeocodeResponse::Temporary { message: f.message },
            None => GeocodeResponse::Unavailable,
        }
    }

    /// One plugin's answer, `found` or `not_found` only, cached before the
    /// provider's gate opens for the next caller. The cache is read again once the
    /// gate is held: a lookup of the same address that was ahead in line has
    /// filled it by then, and the vendor is not asked twice.
    async fn ask_plugin(
        &self,
        plugin: &str,
        label: &str,
        interval: Duration,
        input: &str,
        key: &str,
    ) -> Result<GeocodeResponse, Failed> {
        let fall = |message: String| Failed {
            stop: false,
            message,
        };
        // The `system` account the provider plugin runs as, built before the
        // pacing lock is taken so no database wait sits inside it (reused from
        // its cache once warm).
        let system = crate::services::system_account::context_or_unloaded(&self.services.db).await;
        let gate = self.gate(plugin);
        let Ok(mut last_start) = tokio::time::timeout(MAX_PACE_WAIT, gate.lock()).await else {
            return Err(fall(format!("{plugin} is busy; its rate limit is reached")));
        };
        if let Some(hit) = self.cache_get(key).await {
            return Ok(hit);
        }
        if !interval.is_zero()
            && let Some(at) = last_start.map(|t| t + interval)
        {
            let wait = at.saturating_duration_since(Instant::now());
            if wait > MAX_PACE_WAIT {
                return Err(fall(format!("{plugin} is busy; its rate limit is reached")));
            }
            if !wait.is_zero() {
                tokio::time::sleep(wait).await;
            }
        }
        let Some(tap) = slots::slot(slots::GEO_GEOCODE).map(|s| s.tap) else {
            return Err(fall("the geo.geocode slot is not registered".into()));
        };
        *last_start = Some(Instant::now());
        let state = RequestState::new(system, self.services.clone());
        let outcome = self
            .dispatcher
            .dispatch_to_plugin_outcome(tap, input, plugin, state)
            .await;
        let output = match outcome {
            DispatchOutcome::Ok(result) => result.output,
            DispatchOutcome::NoHandler => {
                return Err(fall(format!("{plugin} does not implement the tap")));
            }
            DispatchOutcome::CpuExhausted => {
                return Err(fall(format!("{plugin} ran out of its CPU budget")));
            }
            DispatchOutcome::WallClockExceeded => {
                return Err(fall(format!("{plugin} ran past its time limit")));
            }
            DispatchOutcome::Failed(e) => return Err(fall(format!("{plugin} failed: {e}"))),
        };
        let answer: GeocodeResponse = serde_json::from_str(&output)
            .map_err(|e| fall(format!("{plugin} gave an unreadable answer: {e}")))?;
        match answer {
            GeocodeResponse::Found {
                latitude,
                longitude,
                label: found_label,
                accuracy,
            } => {
                if !(latitude.is_finite()
                    && longitude.is_finite()
                    && (-90.0..=90.0).contains(&latitude)
                    && (-180.0..=180.0).contains(&longitude))
                {
                    return Err(fall(format!("{plugin} answered coordinates out of range")));
                }
                let answer = GeocodeResponse::Found {
                    latitude,
                    longitude,
                    label: found_label.chars().take(MAX_LABEL_CHARS).collect(),
                    accuracy: accuracy.chars().take(64).collect(),
                };
                self.cache_put(key, label, &answer).await;
                Ok(answer)
            }
            GeocodeResponse::NotFound => {
                self.cache_put(key, label, &GeocodeResponse::NotFound).await;
                Ok(GeocodeResponse::NotFound)
            }
            GeocodeResponse::Temporary { message } => Err(fall(format!("{plugin}: {message}"))),
            GeocodeResponse::Permanent { message } => Err(Failed {
                stop: true,
                message: format!("{plugin}: {message}"),
            }),
            // Only the host answers this; a provider that does is broken.
            GeocodeResponse::Unavailable => Err(fall(format!(
                "{plugin} answered a result only the host may"
            ))),
        }
    }

    /// The gate of `plugin`: held while a call to it is checked against the
    /// cache, paced and made.
    fn gate(&self, plugin: &str) -> Arc<tokio::sync::Mutex<Option<Instant>>> {
        let mut gates = self
            .pace
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        gates.entry(plugin.to_string()).or_default().clone()
    }

    /// A live cached answer, or `None` (also on any database error).
    async fn cache_get(&self, key: &str) -> Option<GeocodeResponse> {
        let now = chrono::Utc::now().timestamp();
        let row: Option<serde_json::Value> = sqlx::query_scalar(
            "SELECT answer FROM geocode_cache WHERE key_hash = $1 AND expires_at > $2",
        )
        .bind(key)
        .bind(now)
        .fetch_optional(&self.db)
        .await
        .map_err(|e| tracing::warn!(error = %e, "geocode cache read failed"))
        .ok()
        .flatten();
        match serde_json::from_value::<GeocodeResponse>(row?).ok()? {
            hit @ (GeocodeResponse::Found { .. } | GeocodeResponse::NotFound) => Some(hit),
            _ => None,
        }
    }

    /// Cache a `found` or `not_found` answer. Failures are not cached, and a
    /// database error is only logged: the answer is still returned.
    async fn cache_put(&self, key: &str, provider: &str, answer: &GeocodeResponse) {
        let ttl = match answer {
            GeocodeResponse::Found { .. } => i64::from(self.cache_days) * 86_400,
            GeocodeResponse::NotFound => NOT_FOUND_TTL_SECS,
            _ => return,
        };
        let Ok(json) = serde_json::to_value(answer) else {
            return;
        };
        let now = chrono::Utc::now().timestamp();
        if let Err(e) = sqlx::query(
            "INSERT INTO geocode_cache (key_hash, provider, answer, created_at, expires_at) \
             VALUES ($1, $2, $3, $4, $5) \
             ON CONFLICT (key_hash) DO UPDATE SET provider = EXCLUDED.provider, \
             answer = EXCLUDED.answer, created_at = EXCLUDED.created_at, \
             expires_at = EXCLUDED.expires_at",
        )
        .bind(key)
        .bind(provider)
        .bind(json)
        .bind(now)
        .bind(now + ttl)
        .execute(&self.db)
        .await
        {
            tracing::warn!(error = %e, "geocode cache write failed");
            return;
        }
        // Expired rows are ignored by every read; sweep them now and then.
        if self
            .writes
            .fetch_add(1, Ordering::Relaxed)
            .is_multiple_of(32)
        {
            let _ = sqlx::query(
                "DELETE FROM geocode_cache WHERE key_hash IN \
                 (SELECT key_hash FROM geocode_cache WHERE expires_at <= $1 LIMIT $2)",
            )
            .bind(now)
            .bind(SWEEP_BATCH)
            .execute(&self.db)
            .await;
        }
    }
}

/// A request after validation and normalisation: what the cache key and the
/// providers see.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Normalised {
    /// The address with whitespace collapsed (case kept: a provider may care).
    pub address: String,
    /// The country bias, upper case.
    pub country: Option<String>,
    /// The language, lower case.
    pub language: Option<String>,
}

/// Validate `request` and normalise it.
///
/// # Errors
///
/// A message for an unsupported version, an empty or too long address (512
/// characters), a control character other than whitespace in the address, a country that is not two
/// letters or a language that is not a short code.
pub fn normalise(request: &GeocodeRequest) -> Result<Normalised, String> {
    if request.v != GEOCODE_REQUEST_VERSION {
        return Err(format!("unsupported request version {}", request.v));
    }
    // The contract's limit is on the address as sent, before whitespace is
    // collapsed.
    if request.address.chars().count() > GEOCODE_ADDRESS_MAX_CHARS {
        return Err(format!(
            "the address is over {GEOCODE_ADDRESS_MAX_CHARS} characters"
        ));
    }
    // A line break from a textarea is whitespace, collapsed below; any other
    // control character (NUL included) is refused.
    if request
        .address
        .chars()
        .any(|c| c.is_control() && !c.is_whitespace())
    {
        return Err("the address has a control character".into());
    }
    let address = request
        .address
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if address.is_empty() {
        return Err("the address is empty".into());
    }
    if address.chars().count() > GEOCODE_ADDRESS_MAX_CHARS {
        return Err(format!(
            "the address is over {GEOCODE_ADDRESS_MAX_CHARS} characters"
        ));
    }
    let country = match request.country.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(c) if c.len() == 2 && c.chars().all(|ch| ch.is_ascii_alphabetic()) => {
            Some(c.to_ascii_uppercase())
        }
        Some(_) => return Err("the country must be a two letter code".into()),
    };
    let language = match request.language.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(l) if l.len() <= 35 && l.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-') => {
            Some(l.to_ascii_lowercase())
        }
        Some(_) => return Err("the language must be a short code such as en".into()),
    };
    Ok(Normalised {
        address,
        country,
        language,
    })
}

/// The cache key: SHA-256 (hex) of the normalised address, country and
/// language. The address is compared case insensitively; the fields are
/// separated by NUL, which validation keeps out of every one of them, so two
/// different requests cannot share a key by sliding text across a boundary.
pub fn cache_key(n: &Normalised) -> String {
    let mut h = Sha256::new();
    h.update(b"geo.geocode/1\0");
    h.update(n.address.to_lowercase().as_bytes());
    h.update(b"\0");
    h.update(n.country.as_deref().unwrap_or("").as_bytes());
    h.update(b"\0");
    h.update(n.language.as_deref().unwrap_or("").as_bytes());
    hex::encode(h.finalize())
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;

    fn req(address: &str, country: Option<&str>, language: Option<&str>) -> GeocodeRequest {
        GeocodeRequest {
            v: 1,
            address: address.into(),
            country: country.map(Into::into),
            language: language.map(Into::into),
        }
    }

    fn key(r: &GeocodeRequest) -> String {
        cache_key(&normalise(r).unwrap())
    }

    #[test]
    fn whitespace_and_case_do_not_change_the_key() {
        let a = key(&req("10 Downing  Street,\n London", Some("gb"), Some("EN")));
        let b = key(&req(" 10 downing street, london ", Some("GB"), Some("en")));
        assert_eq!(a, b);
    }

    #[test]
    fn country_and_language_are_part_of_the_key() {
        let base = key(&req("Springfield", None, None));
        assert_ne!(base, key(&req("Springfield", Some("US"), None)));
        assert_ne!(base, key(&req("Springfield", None, Some("en"))));
        assert_ne!(
            key(&req("Springfield", Some("US"), None)),
            key(&req("Springfield", Some("CA"), None))
        );
    }

    #[test]
    fn text_cannot_slide_across_a_field_boundary() {
        // Without a separator these would hash the same bytes.
        assert_ne!(
            key(&req("Paris", Some("FR"), None)),
            key(&req("ParisFR", None, None))
        );
        assert_ne!(
            key(&req("a", None, Some("en"))),
            key(&req("aen", None, None))
        );
    }

    #[test]
    fn the_request_is_validated() {
        assert!(normalise(&req("", None, None)).is_err());
        assert!(normalise(&req("   \t ", None, None)).is_err());
        assert!(normalise(&req("a\0b", None, None)).is_err());
        assert!(normalise(&req("x", Some("USA"), None)).is_err());
        assert!(normalise(&req("x", Some("1a"), None)).is_err());
        assert!(normalise(&req("x", None, Some("en us"))).is_err());
        let mut r = req("x", None, None);
        r.v = 2;
        assert!(normalise(&r).is_err());
        assert!(normalise(&req(&"a".repeat(512), None, None)).is_ok());
        assert!(normalise(&req(&"a".repeat(513), None, None)).is_err());
        // The limit is on the input: 512 letters and a trailing space is 513.
        assert!(normalise(&req(&format!("{} ", "a".repeat(512)), None, None)).is_err());
        // Characters, not bytes.
        assert!(normalise(&req(&"é".repeat(512), None, None)).is_ok());
    }
}
