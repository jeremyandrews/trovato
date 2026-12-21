#![allow(clippy::unwrap_used, clippy::expect_used)]
//! `POST /cron/{key}` with no usable `CRON_KEY` (B376, BL-87).
//!
//! A site that never set the key must not let a stranger trigger cron: an
//! unset or empty key, or the old example value `default-cron-key`, disables
//! HTTP cron. A real key runs it, and a refused attempt never writes the key
//! it was given into the log.
//!
//! Requires Postgres + Redis (`TestApp`); runs in CI.

mod common;

use std::io::Write;
use std::sync::{Arc, Mutex};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::TestApp;

const DISABLED: &str = "HTTP cron is disabled on this site: set CRON_KEY";
const REAL_KEY: &str = "b376-a-real-cron-key";

// The capture in `a_refused_attempt_does_not_log_the_key_it_submitted` is a
// subscriber scoped to one request. tracing caches each callsite's interest
// process wide: while that capture was the only live subscriber, another test
// refusing a key at the same time on another thread (with no subscriber of its
// own) cached the refusal's callsite as never enabled, and the capture saw
// nothing. A process default that answers every callsite "sometimes" leaves
// each event to the subscriber in scope where it fires, so nothing about
// another thread can be cached against the capture.
//
// Every test here calls this first, before anything it does can log: a
// `Once` holds the others until the install is done, so no thread of this
// target reaches a callsite before the default exists (installed while one
// was registering, the "never" it computed could land after the install).
// Not a constructor before `main`: CI links every target into one binary and
// runs each target as its own process of it, and a constructor would install
// this default in every target's process, where others install their own.
fn every_event_is_decided_in_its_scope() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        tracing::subscriber::set_global_default(EveryCallsiteSometimes)
            .expect("only this target installs a process default subscriber");
    });
}

/// The process default: enables nothing, and caches no callsite as always or
/// never.
struct EveryCallsiteSometimes;

impl tracing::Subscriber for EveryCallsiteSometimes {
    fn register_callsite(
        &self,
        _metadata: &'static tracing::Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        tracing::subscriber::Interest::sometimes()
    }

    fn max_level_hint(&self) -> Option<tracing::level_filters::LevelFilter> {
        // Not `OFF`: the global maximum level is the most verbose of every
        // live subscriber's hint, and this one must never lower it below what
        // the capture asks for.
        Some(tracing::level_filters::LevelFilter::TRACE)
    }

    fn enabled(&self, _metadata: &tracing::Metadata<'_>) -> bool {
        false
    }

    fn new_span(&self, _span: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        // Never called: `enabled` is false for every span.
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _span: &tracing::span::Id, _values: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _span: &tracing::span::Id, _follows: &tracing::span::Id) {}

    fn event(&self, _event: &tracing::Event<'_>) {}

    fn enter(&self, _span: &tracing::span::Id) {}

    fn exit(&self, _span: &tracing::span::Id) {}
}

/// A `MakeWriter` that keeps everything logged.
#[derive(Clone, Default)]
struct Captured(Arc<Mutex<Vec<u8>>>);

impl Write for Captured {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for Captured {
    type Writer = Captured;
    fn make_writer(&'a self) -> Self::Writer {
        self.clone()
    }
}

async fn post_cron(app: &TestApp, key: &str) -> (StatusCode, serde_json::Value) {
    let response = app
        .request(
            Request::post(format!("/cron/{key}"))
                .body(Body::empty())
                .unwrap(),
        )
        .await;
    let status = response.status();
    let bytes = to_bytes(response.into_body(), usize::MAX).await.unwrap();
    (status, serde_json::from_slice(&bytes).unwrap_or_default())
}

fn assert_refused_as_disabled(status: StatusCode, body: &serde_json::Value) {
    assert_eq!(status, StatusCode::FORBIDDEN, "{body:?}");
    assert_eq!(body["status"], "error", "{body:?}");
    assert_eq!(body["message"], DISABLED, "{body:?}");
    assert!(body["tasks"].is_null(), "cron must not have run: {body:?}");
}

#[test]
fn with_no_cron_key_every_key_is_refused() {
    every_event_is_decided_in_its_scope();
    common::run_test(async {
        let app = TestApp::with_config(|c| c.runtime.cron_key = None).await;
        for key in ["default-cron-key", "anything", "status"] {
            let (status, body) = post_cron(&app, key).await;
            assert_refused_as_disabled(status, &body);
        }
    });
}

#[test]
fn the_old_default_set_explicitly_is_still_refused() {
    every_event_is_decided_in_its_scope();
    common::run_test(async {
        // `CRON_KEY=default-cron-key` in the environment, read the way the
        // server reads it; the guard is gone before anything is awaited.
        let resolved = {
            let mut env = trovato_test_utils::env::EnvGuard::new();
            env.set("CRON_KEY", "default-cron-key");
            trovato_kernel::config::Config::from_env()
                .expect("config resolves")
                .runtime
                .cron_key
        };
        assert_eq!(resolved, None, "the retired example value is no key");
        let app = TestApp::with_config(move |c| c.runtime.cron_key = resolved).await;
        for key in ["default-cron-key", "anything"] {
            let (status, body) = post_cron(&app, key).await;
            assert_refused_as_disabled(status, &body);
        }
    });
}

#[test]
fn a_real_key_runs_cron_and_any_other_key_is_refused() {
    every_event_is_decided_in_its_scope();
    common::run_test(async {
        let app = TestApp::with_config(|c| c.runtime.cron_key = Some(REAL_KEY.to_string())).await;

        let (status, body) = post_cron(&app, "wrong-key").await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body:?}");
        assert_eq!(body["status"], "error");
        assert!(body["tasks"].is_null(), "{body:?}");

        for key in ["default-cron-key", "status"] {
            let (status, body) = post_cron(&app, key).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{body:?}");
        }

        let (status, body) = post_cron(&app, REAL_KEY).await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        assert!(
            body["status"] == "completed" || body["status"] == "skipped",
            "{body:?}"
        );
    });
}

#[test]
fn a_refused_attempt_does_not_log_the_key_it_submitted() {
    every_event_is_decided_in_its_scope();
    common::run_test(async {
        let app = TestApp::with_config(|c| c.runtime.cron_key = Some(REAL_KEY.to_string())).await;
        let near_miss = "b376-a-real-cron-kez";

        let captured = Captured::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(captured.clone())
            .with_max_level(tracing::Level::TRACE)
            .with_ansi(false)
            .finish();
        // The subscriber follows the future across the runtime's threads; a
        // thread local default would miss events logged on another worker.
        let status = tracing::instrument::WithSubscriber::with_subscriber(
            post_cron(&app, near_miss),
            subscriber,
        )
        .await
        .0;
        assert_eq!(status, StatusCode::FORBIDDEN);

        let logged = String::from_utf8(captured.0.lock().unwrap().clone()).unwrap();
        assert!(
            logged.contains("cron"),
            "the refusal should be logged at all: {logged:?}"
        );
        assert!(
            !logged.contains(near_miss),
            "the submitted key must not be logged: {logged:?}"
        );
    });
}

/// The static `/cron/status` route shadows `/cron/{key}` for the key `status`;
/// a POST there is still the key handler's.
#[test]
fn posting_to_the_status_path_is_a_key_like_any_other() {
    every_event_is_decided_in_its_scope();
    common::run_test(async {
        let app = TestApp::with_config(|c| c.runtime.cron_key = Some("status".to_string())).await;
        let (status, body) = post_cron(&app, "status").await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
    });
}
