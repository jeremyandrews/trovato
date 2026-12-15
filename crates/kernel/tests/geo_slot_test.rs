#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The `geo.geocode` slot (B320, `docs/design/slots.md`).
//!
//! One contract suite, run against both kinds of provider: the built in one
//! (which answers "not available") and the Nominatim plugin (against a mock
//! Nominatim on `127.0.0.1`, reached through `allow_loopback_http_for_tests`).
//! It holds a found address with its normalised label, `not_found` as a cached
//! answer, the cache serving a second identical lookup with no provider call,
//! and the failure rules of a chain (a temporary failure falls over, a
//! permanent one stops, a trap or unreadable answer falls over). The rest holds
//! the per provider rate limit, the `geo` host interface from
//! `tap_field_validate` (a failed lookup never fails a save) and the deny
//! unless declared rule.
//!
//! Needs PostgreSQL and Redis, and the plugins built by
//! `scripts/ci-build-plugins.sh`.

mod common;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use common::{defer_cleanup, run_test, shared_app};
use sqlx::PgPool;
use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
use trovato_kernel::services::geo::{GeoProvider, GeoService, MAX_PACE_WAIT, cache_key, normalise};
use trovato_kernel::slots::Provider;
use trovato_kernel::tap::{
    DispatchOutcome, RequestServices, RequestState, TapDispatcher, TapRegistry, UserContext,
};
use trovato_sdk::types::{FieldKindRequest, FieldKindValue, GeocodeRequest, GeocodeResponse};
use uuid::Uuid;

const NOMINATIM: &str = "trovato_geo_nominatim";
const SCRIPTED: &str = "test_geo_provider";
const CALLER: &str = "test_geo_caller";

fn plugins_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("plugins")
}

/// The Nominatim plugin reads its settings from `site_config`, which every
/// test shares, so tests that use it take turns, in every process on the
/// database.
static NOMINATIM_TURN: common::SiteLock = common::SiteLock::new("plugin:trovato_geo_nominatim");

/// [`run_test`] with the Nominatim settings to itself: the lock is held until the
/// test's deferred cleanups have restored the settings, panic or not.
fn nominatim_test<F: std::future::Future<Output = ()> + Send>(f: F) {
    run_test(async {
        NOMINATIM_TURN.hold().await;
        f.await;
    });
}

fn dispatcher() -> Arc<TapDispatcher> {
    let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("create runtime");
    for name in [NOMINATIM, SCRIPTED, CALLER] {
        runtime
            .load_plugin(&plugins_dir().join(name))
            .unwrap_or_else(|e| {
                panic!("load '{name}': {e:#}\nbuild it first: ./scripts/ci-build-plugins.sh")
            });
    }
    let runtime = Arc::new(runtime);
    let registry = Arc::new(TapRegistry::from_plugins(&runtime));
    Arc::new(TapDispatcher::new(runtime, registry))
}

fn services(db: &PgPool, d: &Arc<TapDispatcher>) -> RequestServices {
    RequestServices::for_background(db.clone(), None, None, reqwest::Client::new())
        .with_plugin_runtime(Arc::clone(d.runtime()))
}

fn service(
    db: &PgPool,
    d: &Arc<TapDispatcher>,
    providers: Vec<(Provider, Duration)>,
) -> Arc<GeoService> {
    Arc::new(GeoService::new(
        db.clone(),
        providers
            .into_iter()
            .map(|(provider, min_interval)| GeoProvider {
                provider,
                min_interval,
            })
            .collect(),
        Arc::clone(d),
        services(db, d),
        30,
    ))
}

fn plugin(name: &str) -> Provider {
    Provider::Plugin(name.to_string())
}

/// An address no other test or run has used, with its cache row cleaned up.
fn fresh(db: &PgPool, stem: &str) -> String {
    let address = format!("{stem} {}", Uuid::now_v7());
    forget(db, &GeocodeRequest::new(address.clone()));
    address
}

/// Delete the cache row of `request` when the test ends.
fn forget(db: &PgPool, request: &GeocodeRequest) {
    let key = cache_key(&normalise(request).unwrap());
    let db = db.clone();
    defer_cleanup(move || async move {
        sqlx::query("DELETE FROM geocode_cache WHERE key_hash = $1")
            .bind(key)
            .execute(&db)
            .await
            .ok();
    });
}

async fn cache_row(
    db: &PgPool,
    request: &GeocodeRequest,
) -> Option<(String, serde_json::Value, i64, i64)> {
    let key = cache_key(&normalise(request).unwrap());
    sqlx::query_as(
        "SELECT provider, answer, created_at, expires_at FROM geocode_cache WHERE key_hash = $1",
    )
    .bind(key)
    .fetch_optional(db)
    .await
    .unwrap()
}

/// Set a Nominatim site variable for this test; cleanup puts back what was
/// there before.
async fn set_variable(db: &PgPool, name: &str, value: &str) {
    let key = format!("plugin.{NOMINATIM}.{name}");
    let tenant = trovato_kernel::models::DEFAULT_TENANT_ID;
    let before: Option<serde_json::Value> =
        sqlx::query_scalar("SELECT value FROM site_config WHERE tenant_id = $1 AND key = $2")
            .bind(tenant)
            .bind(&key)
            .fetch_optional(db)
            .await
            .unwrap();
    sqlx::query(
        "INSERT INTO site_config (tenant_id, key, value) VALUES ($1, $2, to_jsonb($3::text)) \
         ON CONFLICT (tenant_id, key) DO UPDATE SET value = EXCLUDED.value",
    )
    .bind(tenant)
    .bind(&key)
    .bind(value)
    .execute(db)
    .await
    .unwrap();
    let db = db.clone();
    defer_cleanup(move || async move {
        match before {
            Some(v) => {
                sqlx::query("UPDATE site_config SET value = $3 WHERE tenant_id = $1 AND key = $2")
                    .bind(tenant)
                    .bind(key)
                    .bind(v)
                    .execute(&db)
                    .await
                    .ok()
            }
            None => sqlx::query("DELETE FROM site_config WHERE tenant_id = $1 AND key = $2")
                .bind(tenant)
                .bind(key)
                .execute(&db)
                .await
                .ok(),
        };
    });
}

// ---------------------------------------------------------------------------
// A mock Nominatim
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Captured {
    query: HashMap<String, String>,
    user_agent: Option<String>,
    at: Instant,
}

#[derive(Clone)]
struct MockState {
    seen: Arc<Mutex<Vec<Captured>>>,
    /// Answer by the `q` parameter; anything else is an empty list.
    answers: Arc<Mutex<HashMap<String, (u16, String)>>>,
}

struct MockNominatim {
    port: u16,
    state: MockState,
    task: tokio::task::JoinHandle<()>,
}

impl MockNominatim {
    async fn start() -> Self {
        let state = MockState {
            seen: Arc::default(),
            answers: Arc::default(),
        };
        async fn handle(
            State(s): State<MockState>,
            Query(query): Query<HashMap<String, String>>,
            headers: HeaderMap,
        ) -> (StatusCode, String) {
            let q = query.get("q").cloned().unwrap_or_default();
            s.seen.lock().unwrap().push(Captured {
                query,
                user_agent: headers
                    .get("user-agent")
                    .and_then(|v| v.to_str().ok())
                    .map(str::to_string),
                at: Instant::now(),
            });
            let (status, body) = s
                .answers
                .lock()
                .unwrap()
                .get(&q)
                .cloned()
                .unwrap_or((200, "[]".to_string()));
            (StatusCode::from_u16(status).unwrap(), body)
        }
        let app = axum::Router::new()
            .route("/search", axum::routing::get(handle))
            .with_state(state.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.ok();
        });
        trovato_kernel::host::allow_loopback_http_for_tests(&format!(
            "http://127.0.0.1:{port}/search"
        ));
        Self { port, state, task }
    }

    fn answer(&self, address: &str, status: u16, body: &str) {
        self.state
            .answers
            .lock()
            .unwrap()
            .insert(address.to_string(), (status, body.to_string()));
    }

    fn seen(&self) -> Vec<Captured> {
        self.state.seen.lock().unwrap().clone()
    }

    fn calls_for(&self, address: &str) -> usize {
        self.seen()
            .iter()
            .filter(|c| c.query.get("q").map(String::as_str) == Some(address))
            .count()
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

impl Drop for MockNominatim {
    fn drop(&mut self) {
        self.task.abort();
    }
}

const PLACE: &str = r#"[{"lat":"51.503300","lon":"-0.127600","display_name":"10 Downing Street, Westminster, London, SW1A 2AA, United Kingdom","addresstype":"building","type":"house"}]"#;

// ---------------------------------------------------------------------------
// The contract suite
// ---------------------------------------------------------------------------

/// A provider the suite runs against. Both can be asked for an address that is
/// found and one that is not, and say how many times the vendor was reached.
trait Backend: Send + Sync {
    fn name(&self) -> &'static str;
    fn service(&self) -> Arc<GeoService>;
    /// Make `address` a found place at the far end.
    fn found(&self, address: &str);
    /// Times the far end was asked about `address`.
    fn calls(&self, address: &str) -> usize;
    /// Whether this provider answers at all.
    fn available(&self) -> bool;
}

struct BuiltinBackend(Arc<GeoService>);

impl Backend for BuiltinBackend {
    fn name(&self) -> &'static str {
        "builtin"
    }
    fn service(&self) -> Arc<GeoService> {
        Arc::clone(&self.0)
    }
    fn found(&self, _: &str) {}
    fn calls(&self, _: &str) -> usize {
        0
    }
    fn available(&self) -> bool {
        false
    }
}

struct NominatimBackend {
    mock: MockNominatim,
    service: Arc<GeoService>,
}

impl NominatimBackend {
    async fn new(db: &PgPool, d: &Arc<TapDispatcher>) -> Self {
        let mock = MockNominatim::start().await;
        set_variable(db, "base_url", &mock.url()).await;
        set_variable(db, "contact_email", "ops@geo.example.test").await;
        let service = service(db, d, vec![(plugin(NOMINATIM), Duration::ZERO)]);
        Self { mock, service }
    }
}

impl Backend for NominatimBackend {
    fn name(&self) -> &'static str {
        "nominatim"
    }
    fn service(&self) -> Arc<GeoService> {
        Arc::clone(&self.service)
    }
    fn found(&self, address: &str) {
        self.mock.answer(address, 200, PLACE);
    }
    fn calls(&self, address: &str) -> usize {
        self.mock.calls_for(address)
    }
    fn available(&self) -> bool {
        true
    }
}

async fn contract_suite(db: &PgPool, b: &dyn Backend) {
    let name = b.name();
    let geo = b.service();

    // A found address: coordinates, a label, the provider's accuracy word.
    let address = fresh(db, "10 Downing Street London");
    b.found(&address);
    let req = GeocodeRequest::new(address.clone());
    let answer = geo.lookup(&req).await;
    if !b.available() {
        assert_eq!(answer, GeocodeResponse::Unavailable, "{name}");
        assert!(
            cache_row(db, &req).await.is_none(),
            "{name}: nothing is cached for the built in provider"
        );
        return;
    }
    let GeocodeResponse::Found {
        latitude,
        longitude,
        label,
        accuracy,
    } = answer.clone()
    else {
        panic!("{name}: expected found, got {answer:?}");
    };
    assert!((latitude - 51.5033).abs() < 1e-6, "{name}");
    assert!((longitude + 0.1276).abs() < 1e-6, "{name}");
    assert!(label.starts_with("10 Downing Street"), "{name}: {label}");
    assert_eq!(accuracy, "building", "{name}");
    assert_eq!(b.calls(&address), 1, "{name}");

    // The answer is cached, with its provider and a 30 day expiry.
    let (provider, stored, created, expires) = cache_row(db, &req).await.expect("cache row");
    assert_eq!(provider, format!("plugin:{NOMINATIM}"), "{name}");
    assert_eq!(stored["result"], "found", "{name}");
    assert_eq!(expires - created, 30 * 86_400, "{name}");
    eprintln!(
        "EVIDENCE cache row: provider={provider} answer={stored} ttl_secs={}",
        expires - created
    );

    // A second identical lookup is served from the cache: no provider call.
    // Whitespace and case do not make a different address.
    let again = GeocodeRequest::new(format!("  {}  ", address.to_uppercase()));
    forget(db, &again);
    assert_eq!(geo.lookup(&req).await, answer, "{name}");
    assert_eq!(geo.lookup(&again).await, answer, "{name}");
    assert_eq!(b.calls(&address), 1, "{name}: the cache served the repeats");
    eprintln!(
        "EVIDENCE vendor calls for the address after three lookups: {}",
        b.calls(&address)
    );

    // Not found is an answer, not an error, and is cached for one day.
    let unknown = fresh(db, "Nowhere At All Street");
    let req = GeocodeRequest::new(unknown.clone());
    assert_eq!(geo.lookup(&req).await, GeocodeResponse::NotFound, "{name}");
    assert_eq!(geo.lookup(&req).await, GeocodeResponse::NotFound, "{name}");
    assert_eq!(b.calls(&unknown), 1, "{name}: not_found was cached");
    let (_, stored, created, expires) = cache_row(db, &req).await.expect("cache row");
    assert_eq!(stored["result"], "not_found", "{name}");
    assert_eq!(expires - created, 86_400, "{name}");

    // A country bias and a language are part of the lookup: another key.
    let mut biased = GeocodeRequest::new(address.clone());
    biased.country = Some("gb".into());
    biased.language = Some("en".into());
    forget(db, &biased);
    geo.lookup(&biased).await;
    assert_eq!(b.calls(&address), 2, "{name}: a bias is a different lookup");
}

#[test]
fn the_built_in_provider_meets_the_geocode_contract() {
    run_test(async {
        let app = shared_app().await;
        let d = dispatcher();
        let backend = BuiltinBackend(service(
            &app.db,
            &d,
            vec![(Provider::Builtin, Duration::ZERO)],
        ));
        contract_suite(&app.db, &backend).await;
    });
}

#[test]
fn the_nominatim_plugin_meets_the_geocode_contract() {
    nominatim_test(async {
        let app = shared_app().await;
        let d = dispatcher();
        let backend = NominatimBackend::new(&app.db, &d).await;
        contract_suite(&app.db, &backend).await;

        // What Nominatim received: the address, its bias, a User Agent that
        // names a contact, and only one result asked for.
        let seen = backend.mock.seen();
        assert!(!seen.is_empty());
        let biased = seen
            .iter()
            .find(|c| c.query.contains_key("countrycodes"))
            .expect("the biased lookup reached the mock");
        assert_eq!(biased.query["countrycodes"], "gb");
        assert_eq!(biased.query["accept-language"], "en");
        assert_eq!(biased.query["limit"], "1");
        assert_eq!(biased.query["format"], "jsonv2");
        let agent = biased.user_agent.clone().unwrap();
        assert!(agent.contains("ops@geo.example.test"), "{agent}");
        // Evidence for a reader running with --nocapture: what the mock
        // received and how many times it was reached per address.
        eprintln!("EVIDENCE mock received {} request(s):", seen.len());
        for c in &seen {
            eprintln!(
                "EVIDENCE   query={:?} user-agent={:?}",
                c.query, c.user_agent
            );
        }
    });
}

#[test]
fn failure_answers_are_not_cached() {
    nominatim_test(async {
        let app = shared_app().await;
        let d = dispatcher();
        let backend = NominatimBackend::new(&app.db, &d).await;
        let geo = backend.service();
        let address = fresh(&app.db, "Overloaded Road");
        backend.mock.answer(&address, 503, "busy");
        let req = GeocodeRequest::new(address.clone());
        let first = geo.lookup(&req).await;
        assert!(
            matches!(first, GeocodeResponse::Temporary { .. }),
            "{first:?}"
        );
        assert!(cache_row(&app.db, &req).await.is_none());
        // The vendor recovers: the next lookup asks again and succeeds.
        backend.mock.answer(&address, 200, PLACE);
        assert!(matches!(
            geo.lookup(&req).await,
            GeocodeResponse::Found { .. }
        ));
        assert_eq!(backend.calls(&address), 2);
    });
}

#[test]
fn a_temporary_failure_falls_over_to_the_next_provider() {
    nominatim_test(async {
        let app = shared_app().await;
        let d = dispatcher();
        let mock = MockNominatim::start().await;
        set_variable(&app.db, "base_url", &mock.url()).await;
        set_variable(&app.db, "contact_email", "ops@geo.example.test").await;
        let chain = service(
            &app.db,
            &d,
            vec![
                (plugin(NOMINATIM), Duration::ZERO),
                (plugin(SCRIPTED), Duration::ZERO),
            ],
        );
        // Nominatim is down for this address (503); the scripted provider knows it.
        let address = fresh(&app.db, "ok: Eiffel Tower");
        mock.answer(&address, 503, "busy");
        let req = GeocodeRequest::new(address.clone());
        let answer = chain.lookup(&req).await;
        assert!(
            matches!(&answer, GeocodeResponse::Found { label, .. } if label.starts_with("Scripted: Eiffel")),
            "{answer:?}"
        );
        assert_eq!(mock.calls_for(&address), 1, "the first provider was tried");
        let (provider, ..) = cache_row(&app.db, &req).await.unwrap();
        assert_eq!(
            provider,
            format!("plugin:{SCRIPTED}"),
            "who answered is recorded"
        );

        // The cache serves the repeat: neither provider is reached.
        chain.lookup(&req).await;
        assert_eq!(mock.calls_for(&address), 1);
    });
}

#[test]
fn the_failure_rules_of_a_chain() {
    run_test(async {
        let app = shared_app().await;
        let d = dispatcher();
        let scripted_then_builtin = service(
            &app.db,
            &d,
            vec![
                (plugin(SCRIPTED), Duration::ZERO),
                (Provider::Builtin, Duration::ZERO),
            ],
        );
        let ask = |s: &str| {
            let address = fresh(&app.db, s);
            GeocodeRequest::new(address)
        };
        // A trap, an unreadable answer and coordinates out of range are failed
        // attempts: with no provider left the lookup is temporary, not an error.
        for stem in ["trap:", "junk:", "far:", "temp:"] {
            let r = scripted_then_builtin.lookup(&ask(stem)).await;
            assert!(
                matches!(r, GeocodeResponse::Temporary { .. }),
                "{stem} {r:?}"
            );
        }
        // A permanent answer stops the chain: the second provider is not asked.
        let both = service(
            &app.db,
            &d,
            vec![
                (plugin(SCRIPTED), Duration::ZERO),
                (plugin(NOMINATIM), Duration::ZERO),
            ],
        );
        let r = both.lookup(&ask("perm:")).await;
        assert!(
            matches!(&r, GeocodeResponse::Permanent { message } if message.contains("scripted refusal")),
            "{r:?}"
        );
        // not_found ends the chain too (the answer is the answer).
        assert_eq!(both.lookup(&ask("none:")).await, GeocodeResponse::NotFound);
        // A request the kernel refuses never reaches a provider.
        for bad in ["", "   ", "a\u{0}b"] {
            let r = both.lookup(&GeocodeRequest::new(bad)).await;
            assert!(matches!(r, GeocodeResponse::Permanent { .. }), "{bad:?}");
        }
        let long = GeocodeRequest::new("a".repeat(513));
        assert!(matches!(
            both.lookup(&long).await,
            GeocodeResponse::Permanent { .. }
        ));
        let mut v2 = GeocodeRequest::new("ok: x");
        v2.v = 2;
        assert!(matches!(
            both.lookup(&v2).await,
            GeocodeResponse::Permanent { .. }
        ));
        let mut country = GeocodeRequest::new("ok: x");
        country.country = Some("GBR".into());
        assert!(matches!(
            both.lookup(&country).await,
            GeocodeResponse::Permanent { .. }
        ));
    });
}

#[test]
fn a_provider_is_never_called_faster_than_its_interval() {
    nominatim_test(async {
        let app = shared_app().await;
        let d = dispatcher();
        let mock = MockNominatim::start().await;
        set_variable(&app.db, "base_url", &mock.url()).await;
        set_variable(&app.db, "contact_email", "ops@geo.example.test").await;

        // The manifest asks for a second between calls.
        let info = trovato_kernel::plugin::PluginInfo::parse(
            &plugins_dir()
                .join(NOMINATIM)
                .join("trovato_geo_nominatim.info.toml"),
        )
        .unwrap();
        assert_eq!(info.slots.min_interval_ms["geo.geocode"], 1000);

        // Three different addresses at once, 300 ms apart.
        let interval = Duration::from_millis(300);
        // Arrival at the mock is measured, not the start of the call, so scheduler
        // jitter on a loaded runner (236 ms against 300 ms under coverage) shows;
        // an unthrottled provider would be near 0 ms apart.
        const SLACK: Duration = Duration::from_millis(120);
        let geo = service(&app.db, &d, vec![(plugin(NOMINATIM), interval)]);
        let addresses: Vec<String> = (0..3)
            .map(|i| fresh(&app.db, &format!("Street {i}")))
            .collect();
        for a in &addresses {
            mock.answer(a, 200, PLACE);
        }
        let started = Instant::now();
        let results = lookup_all(&geo, &addresses).await;
        assert!(
            results
                .iter()
                .all(|r| matches!(r, GeocodeResponse::Found { .. })),
            "{results:?}"
        );
        let mut times: Vec<Instant> = mock.seen().iter().map(|c| c.at).collect();
        times.sort();
        assert_eq!(times.len(), 3);
        for pair in times.windows(2) {
            assert!(
                pair[1] - pair[0] >= interval - SLACK,
                "calls {:?} apart, under the {interval:?} interval",
                pair[1] - pair[0]
            );
        }
        // The total runs from before the first call to after the last, so it
        // carries no arrival jitter and keeps the tighter bound.
        assert!(started.elapsed() >= interval * 2 - Duration::from_millis(60));

        // The same uncached address asked twice at once: the second waits for
        // its turn, finds the first one's answer in the cache and does not
        // reach the vendor.
        let geo = service(&app.db, &d, vec![(plugin(NOMINATIM), interval)]);
        let same = fresh(&app.db, "Twice At Once Lane");
        mock.answer(&same, 200, PLACE);
        let results = lookup_all(&geo, &[same.clone(), same.clone()]).await;
        assert!(
            results
                .iter()
                .all(|r| matches!(r, GeocodeResponse::Found { .. })),
            "{results:?}"
        );
        assert_eq!(
            mock.calls_for(&same),
            1,
            "the vendor was asked twice for one address"
        );

        // With no interval at all the gate still keeps one address to one call.
        let geo = service(&app.db, &d, vec![(plugin(NOMINATIM), Duration::ZERO)]);
        let same = fresh(&app.db, "Zero Interval Twice Lane");
        mock.answer(&same, 200, PLACE);
        lookup_all(&geo, &[same.clone(), same.clone(), same.clone()]).await;
        assert_eq!(mock.calls_for(&same), 1);

        // A burst that would wait past the cap is cut short: the call that
        // cannot have its turn in time is a temporary failure and never reaches
        // the vendor.
        let slow = MAX_PACE_WAIT / 2 + Duration::from_millis(300);
        let geo = service(&app.db, &d, vec![(plugin(NOMINATIM), slow)]);
        let burst: Vec<String> = (0..4)
            .map(|i| fresh(&app.db, &format!("Burst {i}")))
            .collect();
        for a in &burst {
            mock.answer(a, 200, PLACE);
        }
        let before = mock.seen().len();
        let results = lookup_all(&geo, &burst).await;
        let found = results
            .iter()
            .filter(|r| matches!(r, GeocodeResponse::Found { .. }))
            .count();
        let temporary = results
            .iter()
            .filter(|r| matches!(r, GeocodeResponse::Temporary { .. }))
            .count();
        assert_eq!(found + temporary, 4, "{results:?}");
        assert!(temporary >= 1, "the cap did not bite: {results:?}");
        assert_eq!(
            mock.seen().len() - before,
            found,
            "only answered calls reached the mock"
        );
    });
}

#[test]
fn nominatim_without_a_contact_is_not_called() {
    nominatim_test(async {
        let app = shared_app().await;
        let d = dispatcher();
        // The public endpoint with no contact_email: refused before any request.
        set_variable(&app.db, "base_url", "").await;
        set_variable(&app.db, "contact_email", "").await;
        let geo = service(&app.db, &d, vec![(plugin(NOMINATIM), Duration::ZERO)]);
        let r = geo
            .lookup(&GeocodeRequest::new(fresh(&app.db, "Anywhere")))
            .await;
        assert!(
            matches!(&r, GeocodeResponse::Temporary { message } if message.contains("contact_email")),
            "{r:?}"
        );
    });
}

// ---------------------------------------------------------------------------
// The `geo` host interface
// ---------------------------------------------------------------------------

/// Run the caller plugin's `tap_field_validate` over one address, as a save does.
async fn validate(
    d: &Arc<TapDispatcher>,
    services: RequestServices,
    address: &str,
) -> serde_json::Value {
    validate_value(d, services, serde_json::json!({"address": address})).await
}

/// [`validate`] over a whole submitted value, such as one that already has a point.
async fn validate_value(
    d: &Arc<TapDispatcher>,
    services: RequestServices,
    value: serde_json::Value,
) -> serde_json::Value {
    let request = FieldKindRequest {
        values: vec![FieldKindValue {
            field: "venue".into(),
            delta: 0,
            kind: format!("{CALLER}:address"),
            settings: serde_json::Value::Null,
            value,
        }],
    };
    let state = RequestState::new(UserContext::anonymous(), services);
    let outcome = d
        .dispatch_to_plugin_outcome(
            "tap_field_validate",
            &serde_json::to_string(&request).unwrap(),
            CALLER,
            state,
        )
        .await;
    let DispatchOutcome::Ok(result) = outcome else {
        panic!("the save's validate tap failed: {outcome:?}");
    };
    serde_json::from_str(&result.output).unwrap()
}

#[test]
fn a_plugin_fills_a_point_on_save_and_a_failure_never_fails_the_save() {
    run_test(async {
        let app = shared_app().await;
        let d = dispatcher();

        // Provider chosen: the point is filled from the answer.
        let geo = service(&app.db, &d, vec![(plugin(SCRIPTED), Duration::ZERO)]);
        let svc = services(&app.db, &d);
        svc.set_geo_service(&geo);
        let found = validate(&d, svc.clone(), &fresh(&app.db, "ok: Eiffel Tower")).await;
        let value = &found["values"][0];
        assert_eq!(value["lat"], 48.8584);
        assert_eq!(value["lon"], 2.2945);
        assert!(
            value["label"]
                .as_str()
                .unwrap()
                .starts_with("Scripted: Eiffel")
        );

        // A provider that is down, a place nobody knows and a refusal: the save
        // is accepted and the point is left empty.
        for stem in ["temp: x", "none: x", "perm: x", "trap: x", "junk: x"] {
            let r = validate(&d, svc.clone(), &fresh(&app.db, stem)).await;
            assert!(
                r["errors"].is_null() || r["errors"].as_array().is_some_and(Vec::is_empty),
                "{stem}: {r}"
            );
            let value = &r["values"][0];
            assert!(
                value.get("lat").is_none() && value.get("lon").is_none(),
                "{stem}: {r}"
            );
            assert!(
                value["address"].as_str().unwrap().starts_with(stem),
                "{stem}"
            );
        }

        // An address edited after it was geocoded: the old point is not kept when
        // the new address has none.
        for stem in ["none: x", "temp: x"] {
            let edited = serde_json::json!({
                "address": fresh(&app.db, stem),
                "lat": 48.8,
                "lon": 2.3,
                "label": "the old address",
            });
            let r = validate_value(&d, svc.clone(), edited).await;
            let value = &r["values"][0];
            assert!(
                value.get("lat").is_none()
                    && value.get("lon").is_none()
                    && value.get("label").is_none(),
                "{stem}: {r}"
            );
        }

        // Only the built in provider: lookups are "not available", the save
        // still succeeds without a point.
        let builtin = service(&app.db, &d, vec![(Provider::Builtin, Duration::ZERO)]);
        let svc = services(&app.db, &d);
        svc.set_geo_service(&builtin);
        let r = validate(&d, svc, &fresh(&app.db, "ok: Eiffel Tower")).await;
        assert!(r["values"][0].get("lat").is_none(), "{r}");
        assert_eq!(
            r["values"][0]["address"]
                .as_str()
                .unwrap()
                .split(' ')
                .next(),
            Some("ok:")
        );

        // No geocoding service bound at all (a serviceless context): the call
        // fails with a host code, which the plugin treats as no point.
        let r = validate(&d, services(&app.db, &d), "ok: Eiffel Tower").await;
        assert!(r["values"][0].get("lat").is_none(), "{r}");
    });
}

#[test]
fn a_plugin_without_the_geo_interface_cannot_call_it() {
    // The caller's wasm with a manifest that does not declare `geo`.
    let dir = std::env::temp_dir().join(format!("trovato_geo_nodecl_{}", Uuid::now_v7()));
    std::fs::create_dir_all(&dir).unwrap();
    let from = plugins_dir().join(CALLER);
    std::fs::copy(
        from.join(format!("{CALLER}.wasm")),
        dir.join(format!("{CALLER}.wasm")),
    )
    .unwrap();
    let manifest = std::fs::read_to_string(from.join(format!("{CALLER}.info.toml")))
        .unwrap()
        .replace(
            "host_interfaces = [\"geo\", \"logging\"]",
            "host_interfaces = [\"logging\"]",
        );
    assert!(!manifest.contains("\"geo\""));
    std::fs::write(dir.join(format!("{CALLER}.info.toml")), manifest).unwrap();

    let mut runtime = PluginRuntime::new(&PluginConfig::default()).unwrap();
    let loaded = runtime.load_plugin(&dir);
    std::fs::remove_dir_all(&dir).ok();
    let err = loaded
        .expect_err("a plugin importing geo without declaring it must not load")
        .to_string();
    assert!(
        err.contains("imports host interface 'geo'") && err.contains("does not declare"),
        "{err}"
    );
}

#[test]
fn a_geocoder_cannot_declare_db_or_mail() {
    // The manifest rule is unit tested; here the real manifests: the example
    // provider offers the slot and declares neither.
    let info = trovato_kernel::plugin::PluginInfo::parse(
        &plugins_dir()
            .join(NOMINATIM)
            .join("trovato_geo_nominatim.info.toml"),
    )
    .unwrap();
    assert_eq!(info.slots.provides, vec!["geo.geocode"]);
    let ifaces = info.capabilities.unwrap().host_interfaces;
    assert!(
        !ifaces.iter().any(|i| i == "db" || i == "mail"),
        "{ifaces:?}"
    );
}

/// Look every address up at once, answers in the order asked.
async fn lookup_all(geo: &Arc<GeoService>, addresses: &[String]) -> Vec<GeocodeResponse> {
    let handles: Vec<_> = addresses
        .iter()
        .map(|a| {
            let geo = Arc::clone(geo);
            let request = GeocodeRequest::new(a.clone());
            tokio::spawn(async move { geo.lookup(&request).await })
        })
        .collect();
    let mut out = Vec::new();
    for h in handles {
        out.push(h.await.unwrap());
    }
    out
}
