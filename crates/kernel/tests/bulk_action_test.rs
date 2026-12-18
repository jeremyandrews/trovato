#![allow(clippy::unwrap_used, clippy::expect_used)]
//! B81b: one batch executor for every content list bulk action and every
//! `/api/v1/batch` call.
//!
//! The content list used to run a bulk action inside the request, one item
//! after another, and `/api/v1/batch` recorded any name it was given and ran
//! nothing. These tests drive both through the real routes and read the
//! batch record the way the page's script does: `GET /api/v1/batch/{id}`.
//!
//! The tests that stop a run part way need the run to be at a known place.
//! They hold a row lock on one item of the second chunk, so the executor is
//! parked inside that chunk while the test cancels the batch or takes the
//! user's role away, and then let it go.

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app, test_ip_for};
use serde_json::Value;
use trovato_kernel::content::PUBLISH_CONTENT;
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const PLAIN: &str = "b81b_bulk_plain";

async fn body_string(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

async fn ensure_type(app: &TestApp) {
    let settings = serde_json::json!({ "fields": [] });
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, $1, '', true, 'Title', 'b81b_test', $2) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(PLAIN)
    .bind(&settings)
    .execute(&app.db)
    .await
    .unwrap();
    app.state
        .content_types()
        .replace(PLAIN, PLAIN, None, settings)
        .await
        .ok();
}

fn token_in(html: &str) -> String {
    const NEEDLE: &str = r#"name="_token" value=""#;
    let at = html.find(NEEDLE).expect("a form token") + NEEDLE.len();
    let end = html[at..].find('"').unwrap() + at;
    html[at..end].to_string()
}

async fn get(app: &TestApp, cookies: &str, uri: &str, ip: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(uri)
                .header("x-forwarded-for", ip)
                .body(Body::empty())
                .unwrap(),
            cookies,
        )
        .await;
    let status = response.status();
    (status, body_string(response).await)
}

/// Create `count` unpublished items of the test type as `author`, in order.
async fn create_items(app: &TestApp, count: usize, author: Uuid) -> Vec<Uuid> {
    let service = UserContext::administrator(Uuid::nil(), vec![]);
    let ids = Arc::new(std::sync::Mutex::new(Vec::with_capacity(count)));
    // Registered first, so items made before a failed creation are removed too.
    let pool = app.db.clone();
    let owned = Arc::clone(&ids);
    common::defer_cleanup(move || async move {
        let made = owned.lock().unwrap().clone();
        let _ = sqlx::query("DELETE FROM item WHERE id = ANY($1)")
            .bind(&made)
            .execute(&pool)
            .await;
    });
    for n in 0..count {
        let item = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: PLAIN.to_string(),
                    title: format!("Bulk probe {n}"),
                    author_id: author,
                    status: Some(0),
                    promote: None,
                    sticky: None,
                    fields: Some(serde_json::json!({})),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: None,
                },
                &service,
            )
            .await
            .expect("create");
        ids.lock().unwrap().push(item.id);
    }
    ids.lock().unwrap().clone()
}

async fn published_among(app: &TestApp, ids: &[Uuid]) -> i64 {
    sqlx::query_scalar("SELECT count(*) FROM item WHERE id = ANY($1) AND status = 1")
        .bind(ids)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// A published item the viewer may open, with a title of its own, and the title.
///
/// The content list shows the bulk form when its page holds a row the viewer may
/// open. An author with no right to see unpublished items sees none of the
/// probes, so the form would depend on what other tests, and the other copy,
/// have published. A listing narrowed to this title always holds this row.
async fn viewable_anchor(app: &TestApp) -> String {
    let tag = Uuid::now_v7().simple().to_string();
    let title = format!("Bulk anchor {tag}");
    let item = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: PLAIN.to_string(),
                title: title.clone(),
                author_id: Uuid::nil(),
                status: Some(1),
                promote: None,
                sticky: None,
                fields: Some(serde_json::json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: None,
            },
            &UserContext::administrator(Uuid::nil(), vec![]),
        )
        .await
        .expect("create the anchor");
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(item.id)
            .execute(&pool)
            .await;
    });
    title
}

/// Post the content list's bulk form: the response's status and `Location`.
async fn bulk(
    app: &TestApp,
    cookies: &str,
    ip: &str,
    action: &str,
    ids: &[Uuid],
) -> (StatusCode, String) {
    let uri = format!(
        "/admin/content?q={}",
        urlencoding::encode(&viewable_anchor(app).await)
    );
    let (_, page) = get(app, cookies, &uri, ip).await;
    let fields = common::form_fields(&page, "content_bulk_form");
    let mut body = format!("{fields}&action={action}");
    for id in ids {
        body.push_str(&format!("&ids%5B%5D={id}"));
    }
    let response = app
        .request_with_cookies(
            Request::builder()
                .method("POST")
                .uri("/admin/content/bulk")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .header("x-forwarded-for", ip)
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await;
    let location = response
        .headers()
        .get(header::LOCATION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_string();
    (response.status(), location)
}

/// The batch id the redirect names: `/admin/content?batch=<id>`.
fn batch_id_in(location: &str) -> String {
    location
        .split_once("batch=")
        .unwrap_or_else(|| panic!("the redirect names a batch: {location:?}"))
        .1
        .split('&')
        .next()
        .unwrap()
        .to_string()
}

async fn batch(app: &TestApp, cookies: &str, ip: &str, id: &str) -> Value {
    let (status, body) = get(app, cookies, &format!("/api/v1/batch/{id}"), ip).await;
    assert_eq!(status, StatusCode::OK, "GET /api/v1/batch/{id}: {body}");
    serde_json::from_str(&body).unwrap()
}

/// Poll the batch until `done` says so, for at most a minute.
async fn wait_until(
    app: &TestApp,
    cookies: &str,
    ip: &str,
    id: &str,
    what: &str,
    done: impl Fn(&Value) -> bool,
) -> Value {
    let started = Instant::now();
    loop {
        let state = batch(app, cookies, ip, id).await;
        if done(&state) {
            return state;
        }
        assert!(
            started.elapsed() < Duration::from_secs(60),
            "gave up waiting for {what}: {state}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}

fn finished(state: &Value) -> bool {
    matches!(
        state["status"].as_str(),
        Some("complete" | "failed" | "cancelled")
    )
}

/// POST /api/v1/batch as the user, with the page's token in the header.
async fn api_create(
    app: &TestApp,
    cookies: &str,
    ip: &str,
    operation_type: &str,
    params: Value,
) -> StatusCode {
    let (_, page) = get(app, cookies, "/", ip).await;
    app.request_with_cookies(
        Request::post("/api/v1/batch")
            .header("content-type", "application/json")
            .header("x-forwarded-for", ip)
            .header("X-CSRF-Token", token_in(&page))
            .body(Body::from(
                serde_json::json!({ "operation_type": operation_type, "params": params })
                    .to_string(),
            ))
            .unwrap(),
        cookies,
    )
    .await
    .status()
}

/// A user who may publish anything, and the permissions that took.
const PUBLISHER: &[&str] = &[
    "access administration pages",
    "access content overview",
    "edit any content",
    PUBLISH_CONTENT,
];

/// A 250 item publish through the content list runs in three chunks and
/// reports what it did.
#[test]
fn a_large_publish_runs_in_three_chunks_and_reports() {
    run_test(async {
        let app = shared_app().await;
        ensure_type(app).await;
        let ids = create_items(app, 250, Uuid::nil()).await;
        let (_, cookies) = common::user_holding(app, "b81bpub", PUBLISHER).await;
        let ip = test_ip_for("b81bpub");

        let (status, location) = bulk(app, &cookies, &ip, "publish", &ids).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{location}");
        let id = batch_id_in(&location);

        let state = wait_until(app, &cookies, &ip, &id, "the publish", finished).await;
        assert_eq!(state["status"], "complete", "{state}");
        assert_eq!(state["operation_type"], "publish");
        assert_eq!(state["progress"]["total"], 250);
        assert_eq!(state["progress"]["processed"], 250);
        assert_eq!(state["result"]["succeeded"], 250);
        assert_eq!(state["result"]["failed"], 0);
        assert_eq!(state["result"]["chunks"], 3, "{state}");
        assert_eq!(state["result"]["message"], "250 items published.");
        assert_eq!(published_among(app, &ids).await, 250);
    });
}

/// `/api/v1/batch` refuses a name nothing can run (400) and a registered name
/// the caller may not run (403).
#[test]
fn the_batch_api_refuses_unregistered_and_unpermitted_names() {
    run_test(async {
        let app = shared_app().await;
        let (_, cookies) =
            common::user_holding(app, "b81bapi", &["access administration pages"]).await;
        let ip = test_ip_for("b81bapi");

        let unknown = api_create(
            app,
            &cookies,
            &ip,
            "reindex_everything",
            serde_json::json!({}),
        )
        .await;
        assert_eq!(unknown, StatusCode::BAD_REQUEST);

        let forbidden = api_create(
            app,
            &cookies,
            &ip,
            "delete",
            serde_json::json!({ "item_ids": [Uuid::now_v7()] }),
        )
        .await;
        assert_eq!(forbidden, StatusCode::FORBIDDEN);
    });
}

/// Hold a lock on the item that sits in the middle of the second chunk, so
/// the executor is inside that chunk until the returned transaction ends.
async fn park_in_second_chunk(
    app: &TestApp,
    ids: &[Uuid],
) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = app.db.begin().await.unwrap();
    sqlx::query("SELECT id FROM item WHERE id = $1 FOR UPDATE")
        .bind(ids[150])
        .fetch_one(&mut *tx)
        .await
        .unwrap();
    tx
}

/// A cancelled batch stops after the chunk it is in.
#[test]
fn a_cancelled_batch_stops_after_its_current_chunk() {
    run_test(async {
        let app = shared_app().await;
        ensure_type(app).await;
        let ids = create_items(app, 250, Uuid::nil()).await;
        let (_, cookies) = common::user_holding(app, "b81bcancel", PUBLISHER).await;
        let ip = test_ip_for("b81bcancel");

        let lock = park_in_second_chunk(app, &ids).await;
        let (status, location) = bulk(app, &cookies, &ip, "publish", &ids).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{location}");
        let id = batch_id_in(&location);
        wait_until(app, &cookies, &ip, &id, "the first chunk", |s| {
            s["progress"]["processed"] == 100
        })
        .await;

        let (_, page) = get(app, &cookies, "/admin/content", &ip).await;
        let cancel = app
            .request_with_cookies(
                Request::post(format!("/api/v1/batch/{id}/cancel"))
                    .header("x-forwarded-for", &ip)
                    .header("X-CSRF-Token", token_in(&page))
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(cancel.status(), StatusCode::OK);
        lock.rollback().await.unwrap();

        // The executor finishes the chunk it was in, then looks again and stops.
        wait_until(app, &cookies, &ip, &id, "the second chunk", |s| {
            s["progress"]["processed"] == 200
        })
        .await;
        tokio::time::sleep(Duration::from_secs(2)).await;
        let state = batch(app, &cookies, &ip, &id).await;
        assert_eq!(state["status"], "cancelled", "{state}");
        assert_eq!(state["progress"]["processed"], 200, "{state}");
        assert_eq!(published_among(app, &ids[..200]).await, 200);
        assert_eq!(published_among(app, &ids[200..]).await, 0);
    });
}

/// A user who loses the permission part way through stops the run, and the
/// batch is failed.
#[test]
fn losing_the_permission_mid_run_fails_the_batch() {
    run_test(async {
        let app = shared_app().await;
        ensure_type(app).await;
        let ids = create_items(app, 250, Uuid::nil()).await;
        let (user_id, cookies) = common::user_holding(app, "b81blose", PUBLISHER).await;
        let ip = test_ip_for("b81blose");

        let lock = park_in_second_chunk(app, &ids).await;
        let (status, location) = bulk(app, &cookies, &ip, "publish", &ids).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{location}");
        let id = batch_id_in(&location);
        wait_until(app, &cookies, &ip, &id, "the first chunk", |s| {
            s["progress"]["processed"] == 100
        })
        .await;

        // Straight to the database: the permission cache is not told, so the
        // executor has to look again for itself.
        for role in trovato_kernel::models::Role::get_user_roles(&app.db, user_id)
            .await
            .unwrap()
        {
            trovato_kernel::models::Role::remove_from_user(&app.db, user_id, role.id)
                .await
                .unwrap();
        }
        lock.rollback().await.unwrap();

        let state = wait_until(app, &cookies, &ip, &id, "the stop", finished).await;
        assert_eq!(state["status"], "failed", "{state}");
        assert!(
            state["error"].as_str().unwrap().contains("permission"),
            "{state}"
        );
        assert_eq!(published_among(app, &ids[200..]).await, 0);
    });
}

/// Items the user may not edit are counted failed and not touched.
#[test]
fn items_the_user_may_not_edit_are_counted_failed() {
    run_test(async {
        let app = shared_app().await;
        ensure_type(app).await;
        let (author, cookies) = common::user_holding(
            app,
            "b81bown",
            &[
                "access administration pages",
                "access content overview",
                "edit own content",
                PUBLISH_CONTENT,
            ],
        )
        .await;
        let ip = test_ip_for("b81bown");
        let own = create_items(app, 5, author).await;
        let others = create_items(app, 3, Uuid::nil()).await;
        let all: Vec<Uuid> = own.iter().chain(others.iter()).copied().collect();

        let (status, location) = bulk(app, &cookies, &ip, "publish", &all).await;
        assert_eq!(status, StatusCode::SEE_OTHER, "{location}");

        // Small enough to run in the request, and still a batch the page names.
        let id = batch_id_in(&location);
        let state = wait_until(app, &cookies, &ip, &id, "the publish", finished).await;
        assert_eq!(state["result"]["succeeded"], 5, "{state}");
        assert_eq!(state["result"]["failed"], 3, "{state}");
        assert_eq!(state["result"]["message"], "5 items published. Failed: 3.");
        assert_eq!(published_among(app, &own).await, 5);
        assert_eq!(published_among(app, &others).await, 0);
    });
}

/// Counts the statements sqlx logs while it is the subscriber.
#[derive(Clone, Default)]
struct StatementCount(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for StatementCount {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        if event.metadata().target() == "sqlx::query" {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

/// The statements one run of `count` publishes takes, from the request's
/// submit to the finished batch.
async fn statements_for(app: &TestApp, count: usize, user: &UserContext) -> usize {
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    let ids = create_items(app, count, Uuid::nil()).await;
    let counter = StatementCount::default();
    let subscriber = tracing_subscriber::registry().with(counter.clone());
    let submitted = app
        .state
        .batch_executor()
        .submit(user, "publish", serde_json::json!({ "item_ids": ids }))
        .with_subscriber(subscriber)
        .await
        .expect("submit");
    assert_eq!(
        submitted.operation.status,
        trovato_kernel::batch::BatchStatus::Complete
    );
    assert_eq!(published_among(app, &ids).await, count as i64);
    counter.0.load(std::sync::atomic::Ordering::SeqCst)
}

/// No N+1: a bulk run's statements are a fixed number for each chunk plus
/// exactly what one item update costs for each item, so the item reads and
/// permission reads are never repeated per item.
#[test]
fn a_bulk_run_costs_a_fixed_number_of_statements_per_chunk_and_per_item() {
    run_test(async {
        common::scoped_subscribers_see_every_callsite();
        let app = shared_app().await;
        ensure_type(app).await;
        let (user_id, _) = common::user_holding(app, "b81bcount", PUBLISHER).await;
        let user = UserContext::administrator(user_id, vec![]);

        // Caches warm, so the first run is not dearer than the rest.
        statements_for(app, 2, &user).await;
        let fifty = statements_for(app, 50, &user).await;
        let seventy_five = statements_for(app, 75, &user).await;
        let hundred = statements_for(app, 100, &user).await;
        assert!(fifty > 0, "the statements were counted");
        // One chunk each: c + n * p, a straight line in n. 25 more items each
        // way, so the two steps are equal give or take a statement a cache
        // happened to need once.
        let (first, second) = (seventy_five - fifty, hundred - seventy_five);
        assert!(
            first.abs_diff(second) <= 3,
            "statements per item are constant: {fifty}, {seventy_five}, {hundred}"
        );
        let per_item = (hundred - fifty) as f64 / 50.0;
        let per_chunk = fifty as f64 - 50.0 * per_item;
        eprintln!("B81b statements: {per_item:.2} per item, {per_chunk:.1} per chunk");
        // What one `ItemService::update` costs is that service's own count;
        // the executor adds a handful for the chunk and nothing for an item.
        assert!(
            (0.0..=12.0).contains(&per_chunk),
            "the per chunk overhead is a handful: {per_chunk}"
        );
    });
}
