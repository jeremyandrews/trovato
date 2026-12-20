#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Provider events at `POST /_in/{endpoint}` (B484a): verified on the raw
//! bytes, stored once under `(endpoint, event id)` and queued to the owning
//! plugin on the routed tenant in one transaction.
//!
//! Requires Postgres and Redis. Every test owns its plugin name, tenants and
//! endpoints, and removes them (an endpoint's removal takes its events and
//! routes with it).

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use trovato_kernel::inbound::endpoint::{self, Rule, RuleKind, Spec};
use trovato_kernel::middleware::{TenantResolution, categorize_path};
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use uuid::Uuid;

const KEY_ENV: &str = "TROVATO_INBOUND_B484A_TEST";
const KEY: &str = "b484a-test-signing-key";
const OTHER_KEY: &str = "b484a-an-older-key";

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[16..].to_string()
}

fn sign(key: &str, body: &[u8]) -> String {
    let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes()).unwrap();
    mac.update(body);
    hex::encode(mac.finalize().into_bytes())
}

fn hmac_options() -> Value {
    trovato_test_utils::env::set_env_default(KEY_ENV, KEY);
    json!({ "key_env": KEY_ENV, "header": "x-signature", "event_id_path": "id" })
}

fn spec(plugin: &str, scheme: &str, options: Value) -> Spec {
    Spec {
        plugin_name: plugin.to_string(),
        scheme: scheme.to_string(),
        options,
        keep_headers: vec![],
        tenant: Some(DEFAULT_TENANT_ID),
        rules: vec![],
    }
}

fn rule(path: &str, kind: RuleKind) -> Rule {
    Rule {
        path: path.to_string(),
        kind,
    }
}

/// A new tenant, removed with everything it owns when the test ends.
async fn tenant(db: &PgPool) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
        .bind(id)
        .bind(format!("b484a-{}", suffix()))
        .execute(db)
        .await
        .unwrap();
    let db = db.clone();
    defer_cleanup(move || async move {
        sqlx::query("DELETE FROM tenant WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await
            .unwrap();
    });
    id
}

/// Create the endpoint for `spec`, and remove it and its queued jobs at the end.
async fn create(db: &PgPool, spec: Spec) -> String {
    let plugin = spec.plugin_name.clone();
    let id = endpoint::create(db, spec).await.unwrap();
    let (db, endpoint_id) = (db.clone(), id.clone());
    defer_cleanup(move || async move {
        sqlx::query("DELETE FROM inbound_endpoint WHERE id = $1")
            .bind(&endpoint_id)
            .execute(&db)
            .await
            .unwrap();
        sqlx::query("DELETE FROM plugin_queue WHERE plugin_name = $1")
            .bind(&plugin)
            .execute(&db)
            .await
            .unwrap();
    });
    id
}

/// An endpoint on a plugin name of its own, with a fixed tenant or rules.
async fn routed_endpoint(
    db: &PgPool,
    scheme: &str,
    options: Value,
    rules: Vec<Rule>,
) -> (String, String) {
    let plugin = format!("b484a_{}", suffix());
    let mut spec = spec(&plugin, scheme, options);
    if !rules.is_empty() {
        spec.tenant = None;
        spec.rules = rules;
    }
    (create(db, spec).await, plugin)
}

async fn post(app: &TestApp, endpoint: &str, body: &[u8], headers: &[(&str, &str)]) -> StatusCode {
    post_response(app, endpoint, body, headers).await.status()
}

async fn post_response(
    app: &TestApp,
    endpoint: &str,
    body: &[u8],
    headers: &[(&str, &str)],
) -> axum::response::Response {
    let mut request = Request::post(format!("/_in/{endpoint}"));
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    app.request(request.body(Body::from(body.to_vec())).unwrap())
        .await
}

/// A signed JSON event with id `id` and the extra fields in `extra`.
async fn post_signed(app: &TestApp, endpoint: &str, id: &str, extra: Value) -> StatusCode {
    let mut body = json!({ "id": id });
    body.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    let body = serde_json::to_vec(&body).unwrap();
    post(app, endpoint, &body, &[("x-signature", &sign(KEY, &body))]).await
}

async fn events(db: &PgPool, endpoint: &str) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM inbound_event WHERE endpoint_id = $1")
        .bind(endpoint)
        .fetch_one(db)
        .await
        .unwrap()
}

async fn jobs(db: &PgPool, plugin: &str) -> Vec<Option<Uuid>> {
    sqlx::query_scalar("SELECT tenant_id FROM plugin_queue WHERE plugin_name = $1 ORDER BY id")
        .bind(plugin)
        .fetch_all(db)
        .await
        .unwrap()
}

#[test]
fn a_signed_event_is_stored_once_and_queued_once() {
    run_test(async {
        let app = shared_app().await;
        let (id, plugin) =
            routed_endpoint(&app.db, "hmac-sha256-header", hmac_options(), vec![]).await;
        let site = tenant(&app.db).await;
        sqlx::query("UPDATE inbound_endpoint SET tenant_id = $2 WHERE id = $1")
            .bind(&id)
            .bind(site)
            .execute(&app.db)
            .await
            .unwrap();

        assert_eq!(
            post_signed(app, &id, "evt_1", json!({})).await,
            StatusCode::OK
        );
        assert_eq!(
            post_signed(app, &id, "evt_1", json!({})).await,
            StatusCode::OK
        );

        assert_eq!(events(&app.db, &id).await, 1);
        let (state, stored, queue, payload, tenant, event): (
            String,
            Vec<u8>,
            String,
            Value,
            Option<Uuid>,
            i64,
        ) = sqlx::query_as(
            "SELECT e.state, e.body, q.queue_name, q.payload, q.tenant_id, e.id \
                 FROM inbound_event e JOIN plugin_queue q ON q.id = e.job_id \
                 WHERE e.endpoint_id = $1 AND q.plugin_name = $2",
        )
        .bind(&id)
        .bind(&plugin)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(state, "queued");
        assert_eq!(stored, br#"{"id":"evt_1"}"#);
        assert_eq!(queue, "inbound");
        assert_eq!(payload, json!({ "event": event }));
        assert_eq!(tenant, Some(site));
        assert_eq!(jobs(&app.db, &plugin).await, vec![Some(site)]);
    });
}

#[test]
fn a_failure_between_the_two_inserts_leaves_neither_row() {
    run_test(async {
        let app = shared_app().await;
        let name = format!("b484a_fail_{}", suffix());
        let id = create(&app.db, spec(&name, "hmac-sha256-header", hmac_options())).await;
        let function = format!("b484a_refuse_{}", suffix());
        // The names are generated here, so the statements are safe to build.
        let run = |db: PgPool, sql: String| async move {
            sqlx::query(sqlx::AssertSqlSafe(sql))
                .execute(&db)
                .await
                .unwrap();
        };
        run(
            app.db.clone(),
            format!(
                "CREATE FUNCTION {function}() RETURNS trigger LANGUAGE plpgsql AS \
                 $$ BEGIN IF NEW.plugin_name = '{name}' THEN RAISE EXCEPTION 'injected'; END IF; RETURN NEW; END $$"
            ),
        )
        .await;
        let (db, dropped) = (app.db.clone(), function.clone());
        defer_cleanup(move || async move {
            run(
                db.clone(),
                format!("DROP TRIGGER IF EXISTS {dropped} ON plugin_queue"),
            )
            .await;
            run(db, format!("DROP FUNCTION IF EXISTS {dropped}()")).await;
        });
        run(
            app.db.clone(),
            format!(
                "CREATE TRIGGER {function} BEFORE INSERT ON plugin_queue \
                 FOR EACH ROW EXECUTE FUNCTION {function}()"
            ),
        )
        .await;

        assert_eq!(
            post_signed(app, &id, "evt_1", json!({})).await,
            StatusCode::SERVICE_UNAVAILABLE
        );
        assert_eq!(events(&app.db, &id).await, 0);
        assert!(jobs(&app.db, &name).await.is_empty());
    });
}

#[test]
fn a_redelivery_gives_a_queued_event_with_no_job_exactly_one_new_job() {
    run_test(async {
        let app = shared_app().await;
        let (id, plugin) =
            routed_endpoint(&app.db, "hmac-sha256-header", hmac_options(), vec![]).await;
        assert_eq!(
            post_signed(app, &id, "evt_1", json!({})).await,
            StatusCode::OK
        );
        sqlx::query("DELETE FROM plugin_queue WHERE plugin_name = $1")
            .bind(&plugin)
            .execute(&app.db)
            .await
            .unwrap();

        for _ in 0..3 {
            assert_eq!(
                post_signed(app, &id, "evt_1", json!({})).await,
                StatusCode::OK
            );
        }
        assert_eq!(jobs(&app.db, &plugin).await.len(), 1);
        assert_eq!(events(&app.db, &id).await, 1);
    });
}

#[test]
fn a_none_body_cannot_claim_another_events_id() {
    run_test(async {
        let app = shared_app().await;
        let (id, _) = routed_endpoint(&app.db, "none", json!({}), vec![]).await;
        let first = br#"{"id":"evt_1","n":1}"#;
        let second = br#"{"id":"evt_1","n":2}"#;
        for body in [first.as_slice(), second, first] {
            assert_eq!(
                post(app, &id, body, &[("x-event-id", "evt_1")]).await,
                StatusCode::OK
            );
        }

        let mut stored: Vec<String> =
            sqlx::query_scalar("SELECT external_id FROM inbound_event WHERE endpoint_id = $1")
                .bind(&id)
                .fetch_all(&app.db)
                .await
                .unwrap();
        stored.sort();
        let mut want: Vec<String> = [first.as_slice(), second]
            .iter()
            .map(|b| hex::encode(Sha256::digest(b)))
            .collect();
        want.sort();
        assert_eq!(stored, want);
    });
}

#[test]
fn the_intake_needs_no_session_csrf_or_token_and_sets_no_cookie() {
    // That an ordinary plugin route refuses such a request is `plugin_api_test`'s to prove.
    run_test(async {
        let app = shared_app().await;
        let (id, _) = routed_endpoint(&app.db, "none", json!({}), vec![]).await;
        let response = post_response(app, &id, b"{}", &[]).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert!(response.headers().get("set-cookie").is_none());
    });
}

#[test]
fn a_request_that_does_not_verify_answers_its_status_and_writes_nothing() {
    run_test(async {
        let app = shared_app().await;
        let (id, plugin) =
            routed_endpoint(&app.db, "hmac-sha256-header", hmac_options(), vec![]).await;
        let (disabled, _) = routed_endpoint(&app.db, "none", json!({}), vec![]).await;
        assert!(endpoint::disable(&app.db, &disabled).await.unwrap());

        let body = br#"{"id":"evt_1"}"#;
        let good = sign(KEY, body);
        let older = sign(OTHER_KEY, body);
        let no_id = sign(KEY, b"{}");
        let oversized = vec![b' '; 1024 * 1024 + 1];
        #[allow(clippy::type_complexity)] // a table of (name, endpoint, body, headers, status)
        let cases: [(&str, &str, &[u8], Vec<(&str, &str)>, StatusCode); 7] = [
            (
                "missing signature",
                &id,
                body,
                vec![],
                StatusCode::BAD_REQUEST,
            ),
            (
                "malformed signature",
                &id,
                body,
                vec![("x-signature", "nothex")],
                StatusCode::BAD_REQUEST,
            ),
            (
                "an older key",
                &id,
                body,
                vec![("x-signature", &older)],
                StatusCode::BAD_REQUEST,
            ),
            (
                "over 1 MB",
                &id,
                &oversized,
                vec![("x-signature", &good)],
                StatusCode::PAYLOAD_TOO_LARGE,
            ),
            (
                "unknown endpoint",
                "0000",
                body,
                vec![("x-signature", &good)],
                StatusCode::NOT_FOUND,
            ),
            (
                "disabled endpoint",
                &disabled,
                body,
                vec![],
                StatusCode::NOT_FOUND,
            ),
            (
                "signed but no event id",
                &id,
                b"{}",
                vec![("x-signature", &no_id)],
                StatusCode::BAD_REQUEST,
            ),
        ];
        for (name, endpoint, body, headers, want) in cases {
            assert_eq!(post(app, endpoint, body, &headers).await, want, "{name}");
        }
        for endpoint in [&id, &disabled] {
            assert_eq!(events(&app.db, endpoint).await, 0);
        }
        assert!(jobs(&app.db, &plugin).await.is_empty());
    });
}

#[test]
fn credentials_are_never_kept_even_when_an_endpoint_lists_them() {
    run_test(async {
        let app = shared_app().await;
        let (id, _) = routed_endpoint(&app.db, "none", json!({}), vec![]).await;
        sqlx::query(
            "UPDATE inbound_endpoint SET keep_headers = \
             '{cookie,authorization,proxy-authorization,x-kept}' WHERE id = $1",
        )
        .bind(&id)
        .execute(&app.db)
        .await
        .unwrap();
        let headers = [
            ("cookie", "session=1"),
            ("authorization", "Basic secret"),
            ("proxy-authorization", "Basic secret"),
            ("x-kept", "yes"),
            ("x-other", "no"),
        ];
        assert_eq!(post(app, &id, b"{}", &headers).await, StatusCode::OK);
        let kept: Value =
            sqlx::query_scalar("SELECT headers FROM inbound_event WHERE endpoint_id = $1")
                .bind(&id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(kept, json!({ "x-kept": "yes" }));
    });
}

#[test]
fn a_fixed_tenant_and_each_rule_route_an_event_and_two_tenants_get_their_own_jobs() {
    run_test(async {
        let app = shared_app().await;
        let (a, b) = (tenant(&app.db).await, tenant(&app.db).await);
        let rules = vec![
            rule("data.object.metadata.tenant", RuleKind::Tenant),
            rule("account", RuleKind::Lookup),
        ];
        let (id, plugin) =
            routed_endpoint(&app.db, "hmac-sha256-header", hmac_options(), rules).await;
        sqlx::query("INSERT INTO inbound_route (endpoint_id, route_value, tenant_id) VALUES ($1, 'acct_1', $2)")
            .bind(&id)
            .bind(b)
            .execute(&app.db)
            .await
            .unwrap();
        let gone = Uuid::now_v7();

        let metadata = |t: Uuid| json!({ "data": { "object": { "metadata": { "tenant": t } } } });
        // A nested path; a path naming no tenant falls to the lookup; the first
        // rule wins over the second; a lookup alone; nothing resolving.
        let cases = [
            ("evt_a", metadata(a), Some(a), "tenant"),
            (
                "evt_gone",
                {
                    let mut e = metadata(gone);
                    e["account"] = json!("acct_1");
                    e
                },
                Some(b),
                "lookup",
            ),
            (
                "evt_both",
                {
                    let mut e = metadata(a);
                    e["account"] = json!("acct_1");
                    e
                },
                Some(a),
                "tenant",
            ),
            (
                "evt_lookup",
                json!({ "account": "acct_1" }),
                Some(b),
                "lookup",
            ),
            ("evt_none", json!({ "account": "acct_unknown" }), None, ""),
        ];
        for (event, extra, _, _) in &cases {
            assert_eq!(
                post_signed(app, &id, event, extra.clone()).await,
                StatusCode::OK,
                "{event}"
            );
        }
        for (event, _, tenant, kind) in cases {
            let (state, routed_to, routed_by): (String, Option<Uuid>, Option<Value>) = sqlx::query_as(
                "SELECT state, tenant_id, routed_by FROM inbound_event WHERE endpoint_id = $1 AND external_id = $2",
            )
            .bind(&id)
            .bind(event)
            .fetch_one(&app.db)
            .await
            .unwrap();
            assert_eq!(routed_to, tenant, "{event}");
            assert_eq!(
                state,
                if tenant.is_some() {
                    "queued"
                } else {
                    "unrouted"
                },
                "{event}"
            );
            assert_eq!(
                routed_by.map(|r| r["kind"].clone()).unwrap_or(json!("")),
                json!(kind),
                "{event}"
            );
        }
        // Four routed events, each job on its own tenant; the unrouted one has none.
        assert_eq!(
            jobs(&app.db, &plugin).await,
            vec![Some(a), Some(b), Some(a), Some(b)]
        );
    });
}

#[test]
fn a_body_that_routing_needs_as_json_but_is_not_answers_400() {
    run_test(async {
        let app = shared_app().await;
        let (id, _) = routed_endpoint(
            &app.db,
            "none",
            json!({}),
            vec![rule("account", RuleKind::Lookup)],
        )
        .await;
        assert_eq!(
            post(app, &id, b"not json", &[]).await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(events(&app.db, &id).await, 0);
    });
}

#[test]
fn a_signed_event_id_holding_nul_is_refused_without_a_write() {
    run_test(async {
        let app = shared_app().await;
        let (id, _) = routed_endpoint(&app.db, "hmac-sha256-header", hmac_options(), vec![]).await;
        let body = br#"{"id":"evt\u0000x"}"#;
        let status = post(app, &id, body, &[("x-signature", &sign(KEY, body))]).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(events(&app.db, &id).await, 0);
    });
}

#[test]
fn a_full_none_endpoint_still_acknowledges_a_duplicate_and_restores_its_job() {
    run_test(async {
        let app = shared_app().await;
        let (id, plugin) =
            routed_endpoint(&app.db, "none", json!({ "queued_cap": 1 }), vec![]).await;
        assert_eq!(post(app, &id, b"1", &[]).await, StatusCode::OK);
        sqlx::query("DELETE FROM plugin_queue WHERE plugin_name = $1")
            .bind(&plugin)
            .execute(&app.db)
            .await
            .unwrap();
        assert_eq!(post(app, &id, b"1", &[]).await, StatusCode::OK);
        assert_eq!(post(app, &id, b"1", &[]).await, StatusCode::OK);
        assert_eq!(
            post(app, &id, b"2", &[]).await,
            StatusCode::TOO_MANY_REQUESTS
        );
        assert_eq!(jobs(&app.db, &plugin).await.len(), 1);
        assert_eq!(events(&app.db, &id).await, 1);
    });
}

/// `n` concurrent posts of the bodies `body(0..n)`, as their statuses.
async fn post_together(
    app: &'static TestApp,
    endpoint: &str,
    n: usize,
    body: impl Fn(usize) -> Vec<u8>,
) -> Vec<StatusCode> {
    let mut set = tokio::task::JoinSet::new();
    for i in 0..n {
        let (endpoint, body) = (endpoint.to_string(), body(i));
        set.spawn(async move { post(app, &endpoint, &body, &[]).await });
    }
    set.join_all().await
}

#[test]
fn concurrent_events_cannot_pass_a_none_endpoints_cap() {
    run_test(async {
        let app = shared_app().await;
        let (id, _) = routed_endpoint(&app.db, "none", json!({ "queued_cap": 2 }), vec![]).await;
        let statuses = post_together(app, &id, 8, |i| i.to_string().into_bytes()).await;
        assert_eq!(statuses.iter().filter(|s| s.is_success()).count(), 2);
        assert_eq!(events(&app.db, &id).await, 2);
    });
}

#[test]
fn concurrent_redeliveries_restore_one_job() {
    run_test(async {
        let app = shared_app().await;
        let (id, plugin) = routed_endpoint(&app.db, "none", json!({}), vec![]).await;
        assert_eq!(post(app, &id, b"1", &[]).await, StatusCode::OK);
        sqlx::query("DELETE FROM plugin_queue WHERE plugin_name = $1")
            .bind(&plugin)
            .execute(&app.db)
            .await
            .unwrap();
        let statuses = post_together(app, &id, 8, |_| b"1".to_vec()).await;
        assert!(statuses.iter().all(|s| s.is_success()));
        assert_eq!(jobs(&app.db, &plugin).await.len(), 1);
    });
}

#[test]
fn a_none_endpoint_refuses_events_past_its_queued_cap() {
    run_test(async {
        let app = shared_app().await;
        let (id, _) = routed_endpoint(&app.db, "none", json!({ "queued_cap": 2 }), vec![]).await;
        let statuses = [
            post(app, &id, b"1", &[]).await,
            post(app, &id, b"2", &[]).await,
            post(app, &id, b"3", &[]).await,
        ];
        assert_eq!(
            statuses,
            [
                StatusCode::OK,
                StatusCode::OK,
                StatusCode::TOO_MANY_REQUESTS
            ]
        );
        assert_eq!(events(&app.db, &id).await, 2);
    });
}

#[test]
fn a_tenant_that_is_missing_inactive_or_the_default_is_handled_as_each_rule_says() {
    run_test(async {
        let app = shared_app().await;
        let (off, on) = (tenant(&app.db).await, tenant(&app.db).await);
        sqlx::query("UPDATE tenant SET status = false WHERE id = $1")
            .bind(off)
            .execute(&app.db)
            .await
            .unwrap();
        let rules = vec![
            rule("t", RuleKind::Tenant),
            rule("account", RuleKind::Lookup),
        ];
        let (id, plugin) = routed_endpoint(&app.db, "none", json!({}), rules).await;
        sqlx::query("INSERT INTO inbound_route (endpoint_id, route_value, tenant_id) VALUES ($1, 'off', $2), ($1, 'on', $3)")
            .bind(&id)
            .bind(off)
            .bind(on)
            .execute(&app.db)
            .await
            .unwrap();
        // An inactive tenant resolves by neither rule; the default tenant is
        // the network, whose jobs carry no tenant.
        for body in [
            json!({ "t": off, "n": 1 }),
            json!({ "account": "off", "n": 2 }),
            json!({ "t": DEFAULT_TENANT_ID, "n": 3 }),
            json!({ "account": "on", "n": 4 }),
        ] {
            let body = serde_json::to_vec(&body).unwrap();
            assert_eq!(post(app, &id, &body, &[]).await, StatusCode::OK);
        }
        assert_eq!(jobs(&app.db, &plugin).await, vec![None, Some(on)]);
        assert_eq!(events(&app.db, &id).await, 4);
    });
}

#[test]
fn an_endpoint_whose_key_variable_is_unset_answers_503() {
    run_test(async {
        let app = shared_app().await;
        let mut options = hmac_options();
        options["key_env"] = json!("TROVATO_INBOUND_B484A_NEVER_SET");
        let (id, _) = routed_endpoint(&app.db, "hmac-sha256-header", options, vec![]).await;
        let body = br#"{"id":"evt_1"}"#;
        let status = post(app, &id, body, &[("x-signature", &sign(KEY, body))]).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(events(&app.db, &id).await, 0);
    });
}

#[test]
fn the_intake_has_its_own_rate_limit_bucket() {
    run_test(async {
        assert_eq!(categorize_path("/_in/abc", "POST"), "inbound");
        assert_eq!(categorize_path("/_in/abc", "GET"), "page");
        let app = TestApp::with_rate_limits(|_| {}).await;
        let (limit, _) = app.state.rate_limiter().config().bucket("inbound").unwrap();
        let ip = common::test_ip_for(&Uuid::now_v7().to_string());
        let mut refused = 0;
        for _ in 0..limit + 5 {
            let status = post(&app, "0000", b"{}", &[("x-forwarded-for", &ip)]).await;
            refused += u32::from(status == StatusCode::TOO_MANY_REQUESTS);
        }
        assert_eq!(refused, 5);
    });
}

#[test]
fn endpoints_that_break_the_rules_are_refused() {
    run_test(async {
        let app = shared_app().await;
        let plugin = format!("b484a_{}", suffix());
        let with_rules = |rules: Vec<Rule>, tenant: Option<Uuid>| Spec {
            tenant,
            rules,
            ..spec(&plugin, "none", json!({}))
        };
        let mut env_outside = hmac_options();
        env_outside["key_env"] = json!("DATABASE_URL");
        let cases = [
            (
                "a key variable outside the prefix",
                spec(&plugin, "hmac-sha256-header", env_outside),
            ),
            (
                "a malformed path",
                with_rules(vec![rule("a[0].b", RuleKind::Lookup)], None),
            ),
            (
                "a path too deep",
                with_rules(vec![rule("a.b.c.d.e.f.g.h.i", RuleKind::Lookup)], None),
            ),
            (
                "a tenant and rules",
                with_rules(vec![rule("a", RuleKind::Lookup)], Some(DEFAULT_TENANT_ID)),
            ),
            ("neither a tenant nor rules", with_rules(vec![], None)),
            ("an unknown scheme", spec(&plugin, "stripe-v1", json!({}))),
            (
                "a kept cookie",
                Spec {
                    keep_headers: vec!["cookie".into()],
                    ..spec(&plugin, "none", json!({}))
                },
            ),
            (
                "too many kept headers",
                Spec {
                    keep_headers: (0..17).map(|n| format!("x-{n}")).collect(),
                    ..spec(&plugin, "none", json!({}))
                },
            ),
        ];
        for (name, spec) in cases {
            assert!(endpoint::create(&app.db, spec).await.is_err(), "{name}");
        }
        let stored: i64 =
            sqlx::query_scalar("SELECT count(*) FROM inbound_endpoint WHERE plugin_name = $1")
                .bind(&plugin)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(stored, 0);
    });
}

const NETWORK_HOST: &str = "network.b484a-inbound.invalid";
const ALIAS_HOST: &str = "old.b484a-inbound.invalid";

fn host_app() -> &'static TestApp {
    static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(TestApp::with_config(|config| {
                config.runtime.tenant_resolution = TenantResolution::Host;
                config.runtime.network_host = Some(NETWORK_HOST.to_string());
                config.runtime.site_url_aliases = vec![ALIAS_HOST.to_string()];
            }))
        })
        .join()
        .expect("host-mode test app init thread panicked")
    })
}

#[test]
fn with_a_network_host_the_intake_answers_there_and_nowhere_else() {
    run_test(async {
        let app = host_app();
        let (id, _) = routed_endpoint(&app.db, "none", json!({}), vec![]).await;
        let site = tenant(&app.db).await;
        let site_host = format!("site-{}.b484a-inbound.invalid", suffix());
        sqlx::query("INSERT INTO tenant_domain (tenant_id, hostname) VALUES ($1, $2)")
            .bind(site)
            .bind(&site_host)
            .execute(&app.db)
            .await
            .unwrap();
        app.state
            .tenant_domains()
            .reload_from_db(&app.db)
            .await
            .unwrap();
        let directory = app.state.clone();
        let db = app.db.clone();
        defer_cleanup(move || async move {
            sqlx::query("DELETE FROM tenant_domain WHERE tenant_id = $1")
                .bind(site)
                .execute(&db)
                .await
                .unwrap();
            directory
                .tenant_domains()
                .reload_from_db(&db)
                .await
                .unwrap();
        });
        assert!(
            app.state.tenant_domains().contains(&site_host),
            "the site host names a real site"
        );
        assert_eq!(
            post(app, &id, b"{}", &[("host", NETWORK_HOST)]).await,
            StatusCode::OK
        );
        assert_eq!(
            post(app, &id, b"[]", &[("host", &site_host)]).await,
            StatusCode::NOT_FOUND
        );
        for (path, host) in [
            (format!("/it/_in/{id}"), site_host.as_str()),
            (format!("/it/_in/{id}"), NETWORK_HOST),
            (format!("/_in/{id}"), ALIAS_HOST),
        ] {
            let request = Request::post(path.as_str()).header("host", host);
            let response = app.request(request.body(Body::from("[1]")).unwrap()).await;
            assert_eq!(response.status(), StatusCode::NOT_FOUND, "{path} on {host}");
        }
        assert_eq!(events(&app.db, &id).await, 1);
    });
}
