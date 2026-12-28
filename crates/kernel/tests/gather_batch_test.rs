#![allow(clippy::unwrap_used, clippy::expect_used)]
//! BG11 part 15: a stored `item` gather runs in the background, by keyset
//! cursor, into private file parts, and the requester downloads the file once.
//!
//! The tests drive the real routes (`POST /api/v1/gather/{id}/export`,
//! `GET /api/v1/gather-export/{id}/download`) and drain the export queue by
//! calling the drain arm directly, as `embed_async_test` drives its drain.
//! Rows are seeded with one set based `INSERT ... SELECT generate_series(...)`.
//!
//! Every test takes its turn ([`serial`]) from its first export request to the
//! end of its body, in this process and against another one: the drain claims
//! every export job in the database, and a test must drain only its own. What
//! a test seeds of its own (its type, users, items and gather) it seeds before
//! taking its turn, so a test seeding 25,000 rows does not make the others
//! wait for it, and it seeds rows in bulk without `item`'s row triggers
//! ([`seed_rows`]), which cost about a millisecond a row and were most of the
//! 25,000 row tests' time.

mod common;

use std::collections::BTreeSet;
use std::sync::{Arc, OnceLock};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, run_test, test_ip_for};
use serde_json::{Value, json};
use trovato_kernel::gather::{
    FilterOperator, FilterValue, GatherQuery, QueryContext, QueryDefinition, QueryDisplay,
    QueryFilter,
};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use trovato_kernel::telemetry::profile::{RequestProfile, scope as profile_scope};
use uuid::Uuid;

static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const PASSWORD: &str = "test-password-123";
const NETWORK_HOST: &str = "network.bg11p15-test.invalid";
const BASE_DOMAIN: &str = "bg11p15-test.invalid";

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

async fn text(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 64 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).into_owned()
}

// -------------------------------------------------------------------------
// The apps
// -------------------------------------------------------------------------

/// The app with the field-access reference plugin loaded: its rules deny
/// `ssn` on type `person` to a viewer without `view pii`.
static FIELD_APP: OnceLock<TestApp> = OnceLock::new();

fn field_app() -> &'static TestApp {
    install_query_listener();
    FIELD_APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_field_app()))
            .join()
            .expect("field-access app init thread panicked")
    })
}

const FIELD_PLUGIN: &str = "trovato_field_access_ref";

async fn build_field_app() -> TestApp {
    let _boot = BOOT.lock().await;
    let source = common::project_root().join("plugins").join(FIELD_PLUGIN);
    let wasm = format!("{FIELD_PLUGIN}.wasm");
    let info = format!("{FIELD_PLUGIN}.info.toml");
    assert!(
        source.join(&wasm).exists(),
        "fixture '{FIELD_PLUGIN}' is not built: ./scripts/ci-build-plugins.sh"
    );
    let plugins_dir =
        std::env::temp_dir().join(format!("trovato-gbx-fa-{}", Uuid::now_v7().simple()));
    let target = plugins_dir.join(FIELD_PLUGIN);
    std::fs::create_dir_all(&target).expect("temporary plugins directory");
    for file in [&wasm, &info] {
        std::fs::copy(source.join(file), target.join(file)).expect("copy the fixture plugin");
    }
    // Enabled for the boot and put back as it was, on a pool of its own: the
    // shared app is not built only to lend this its pool.
    let dir = plugins_dir.clone();
    let app = common::plugin_turns::in_plugin_status_turns(
        &[FIELD_PLUGIN],
        common::boot_with_plugins_enabled(&[FIELD_PLUGIN], move |config| {
            config.plugins_dirs = vec![dir];
        }),
    )
    .await;
    std::fs::remove_dir_all(&plugins_dir).ok();
    app
}

/// One app is built at a time: the field-access app's boot enables its
/// fixture in `plugin_status`, and the host app built at that moment would
/// load it too.
static BOOT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

static HOST_APP: OnceLock<TestApp> = OnceLock::new();

/// A `host` mode app: two sites on two hosts.
fn host_app() -> &'static TestApp {
    install_query_listener();
    HOST_APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let _boot = BOOT.lock().await;
                TestApp::for_site(|config| {
                    config.runtime.tenant_resolution =
                        trovato_kernel::middleware::TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                })
                .await
            })
        })
        .join()
        .expect("host app init thread panicked")
    })
}

// -------------------------------------------------------------------------
// Seeding
// -------------------------------------------------------------------------

/// An item type of this test's own, removed when the test ends. Registered
/// before anything that uses it, so its cleanup runs after theirs.
async fn make_type(app: &TestApp, name: &str) {
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, $1, '', true, 'Title', 'gbx_test', '{\"fields\": []}'::jsonb) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(name)
    .execute(&app.db)
    .await
    .unwrap();
    app.state
        .content_types()
        .replace(name, name, None, json!({ "fields": [] }))
        .await
        .ok();
    let db = app.db.clone();
    let name = name.to_string();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(&name)
            .execute(&db)
            .await;
        let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
            .bind(&name)
            .execute(&db)
            .await;
    });
}

/// `count` published items of `item_type` on `tenant` (the default site when
/// `None`), seeded by [`seed_rows`].
async fn seed_items(
    app: &TestApp,
    item_type: &str,
    count: i64,
    author: Uuid,
    tenant: Option<Uuid>,
) {
    seed_rows(app, item_type, count, author, tenant, 1, "Row").await;
}

/// `count` items of `item_type` with `status`, titled `"{title} {n}"`, in one
/// statement, removed when the test ends.
///
/// The rows are written in a transaction of their own as a replica session
/// (`SET LOCAL`, so no other connection is touched), which skips `item`'s
/// row triggers. Those triggers cost about a millisecond a row: 25,000 rows
/// took 28 s alone and 60 s with the file's other tests running, which was
/// most of what the two 25,000 row tests spent, and the export never reads
/// what they write (`search_vector`, `filter_values`, the search queue). The
/// one column a trigger sets that the export does read, `kind`, is written
/// here as `item_set_kind` would write it, and every reference is to a row
/// that exists, as the skipped key checks would require.
///
/// They are removed the same way, by a cleanup registered here: nothing
/// refers to a seeded row (the export writes only `gather_export_job`), so
/// the skipped cascades have nothing to delete, and the deletes do not queue
/// 25,000 search removals either.
async fn seed_rows(
    app: &TestApp,
    item_type: &str,
    count: i64,
    author: Uuid,
    tenant: Option<Uuid>,
    status: i16,
    title: &str,
) {
    let mut tx = app.db.begin().await.expect("begin the seed");
    sqlx::query("SET LOCAL session_replication_role = replica")
        .execute(&mut *tx)
        .await
        .expect("a replica session for the seed");
    sqlx::query(
        "INSERT INTO item (id, type, kind, title, author_id, status, created, changed, fields, language, tenant_id) \
         SELECT gen_random_uuid(), $1, \
                (SELECT item_kind_code(kind) FROM item_type WHERE type = $1), \
                $6 || ' ' || n, $2, $5, 1700000000 + n, 1700000000 + n, \
                '{}'::jsonb, 'en', COALESCE($4, '0193a5a0-0001-7000-8000-000000000001'::uuid) \
         FROM generate_series(1, $3::bigint) n",
    )
    .bind(item_type)
    .bind(author)
    .bind(count)
    .bind(tenant)
    .bind(status)
    .bind(title)
    .execute(&mut *tx)
    .await
    .expect("seed items");
    tx.commit().await.expect("commit the seed");

    let db = app.db.clone();
    let item_type = item_type.to_string();
    let title = format!("{title} %");
    defer_cleanup(move || async move {
        let Ok(mut tx) = db.begin().await else { return };
        let _ = sqlx::query("SET LOCAL session_replication_role = replica")
            .execute(&mut *tx)
            .await;
        let _ =
            sqlx::query("DELETE FROM item WHERE type = $1 AND author_id = $2 AND title LIKE $3")
                .bind(&item_type)
                .bind(author)
                .bind(&title)
                .execute(&mut *tx)
                .await;
        let _ = tx.commit().await;
    });
}

fn gather_over(query_id: &str, definition: QueryDefinition) -> GatherQuery {
    GatherQuery {
        query_id: query_id.to_string(),
        label: query_id.to_string(),
        description: None,
        definition,
        display: serde_json::from_value::<QueryDisplay>(json!({ "items_per_page": 50 }))
            .expect("display"),
        plugin: "core".to_string(),
        created: 0,
        changed: 0,
    }
}

fn type_definition(item_type: &str) -> QueryDefinition {
    QueryDefinition {
        base_table: "item".to_string(),
        item_type: Some(item_type.to_string()),
        stage_aware: true,
        ..Default::default()
    }
}

/// Register a gather for the length of the test.
async fn register(app: &TestApp, query: GatherQuery) {
    let id = query.query_id.clone();
    app.state
        .gather()
        .register_query(query)
        .await
        .expect("register the gather");
    let gather = app.state.gather().clone();
    defer_cleanup(move || async move {
        let _ = gather.delete_query(&id).await;
    });
}

/// Remove the exports of `query_id`, their parts and queue rows, when the
/// test ends.
fn clean_exports_of(app: &TestApp, query_id: &str) {
    let db = app.db.clone();
    let storage = app.state.files().storage().clone();
    let query_id = query_id.to_string();
    defer_cleanup(move || async move {
        let rows: Vec<(Uuid, Value)> =
            sqlx::query_as("SELECT id, parts FROM gather_export_job WHERE query_id = $1")
                .bind(&query_id)
                .fetch_all(&db)
                .await
                .unwrap_or_default();
        for (id, parts) in rows {
            for part in parts.as_array().cloned().unwrap_or_default() {
                if let Some(uri) = part["uri"].as_str() {
                    let _ = storage.delete(uri).await;
                }
            }
            let _ = sqlx::query(
                "DELETE FROM plugin_queue WHERE plugin_name = '__kernel_gather_export' \
                 AND payload->>'export_id' = $1",
            )
            .bind(id.to_string())
            .execute(&db)
            .await;
        }
        let _ = sqlx::query("DELETE FROM gather_export_job WHERE query_id = $1")
            .bind(&query_id)
            .execute(&db)
            .await;
    });
}

// -------------------------------------------------------------------------
// Requests
// -------------------------------------------------------------------------

fn token_in(html: &str) -> String {
    for needle in [r#"name="_token" value=""#, r#"name="csrf-token" content=""#] {
        if let Some(at) = html.find(needle) {
            let at = at + needle.len();
            let end = html[at..].find('"').unwrap() + at;
            return html[at..end].to_string();
        }
    }
    panic!("no CSRF token in the page");
}

async fn call(
    app: &TestApp,
    host: Option<&str>,
    cookies: &str,
    ip: &str,
    method: &str,
    uri: &str,
) -> (StatusCode, header::HeaderMap, String) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-forwarded-for", ip);
    if method == "POST" {
        let mut page = Request::get("/").header("x-forwarded-for", ip);
        if let Some(host) = host {
            page = page.header(header::HOST, host);
        }
        let page = app
            .request_with_cookies(page.body(Body::empty()).unwrap(), cookies)
            .await;
        request = request.header("X-CSRF-Token", token_in(&text(page).await));
    }
    if let Some(host) = host {
        request = request.header(header::HOST, host);
    }
    let response = app
        .request_with_cookies(request.body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let headers = response.headers().clone();
    (status, headers, text(response).await)
}

/// Ask for an export of `query_id`: the status and the answer's JSON.
async fn request_export(
    app: &TestApp,
    host: Option<&str>,
    cookies: &str,
    ip: &str,
    query_id: &str,
) -> (StatusCode, Value) {
    let (status, _, body) = call(
        app,
        host,
        cookies,
        ip,
        "POST",
        &format!("/api/v1/gather/{query_id}/export"),
    )
    .await;
    let json = serde_json::from_str(&body).unwrap_or(Value::String(body));
    (status, json)
}

async fn download(
    app: &TestApp,
    host: Option<&str>,
    cookies: &str,
    ip: &str,
    export_id: &str,
) -> (StatusCode, header::HeaderMap, String) {
    call(
        app,
        host,
        cookies,
        ip,
        "GET",
        &format!("/api/v1/gather-export/{export_id}/download"),
    )
    .await
}

async fn parts_of(app: &TestApp, export_id: &str) -> Value {
    sqlx::query_scalar("SELECT parts FROM gather_export_job WHERE id = $1::uuid")
        .bind(export_id)
        .fetch_one(&app.db)
        .await
        .unwrap()
}

/// Drain the export queue until the export is `ready`. A drain started by the
/// route (which nudges the queue when an export is requested) may hold the
/// claimed job while this one finds nothing to claim, so a pass that did not
/// finish waits a moment and asks again, for as long as five minutes.
async fn run_to_ready(app: &TestApp, export_id: &str) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
    while std::time::Instant::now() < deadline {
        app.state.cron().drain_gather_export_jobs().await.unwrap();
        let (status, error): (String, Option<String>) =
            sqlx::query_as("SELECT status, error FROM gather_export_job WHERE id = $1::uuid")
                .bind(export_id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        match status.as_str() {
            "ready" => return,
            "failed" => panic!("the export failed: {error:?}"),
            _ => tokio::time::sleep(std::time::Duration::from_millis(100)).await,
        }
    }
    panic!("the export never became ready");
}

/// The item ids of a JSON Lines body, in order.
fn ids_of(body: &str) -> Vec<String> {
    body.lines()
        .filter(|l| !l.trim().is_empty())
        .map(|l| {
            let row: Value = serde_json::from_str(l).expect("a JSON line");
            row["id"].as_str().expect("a row id").to_string()
        })
        .collect()
}

/// Remove the account `id` when the test ends. Registered as the account is
/// made, so it runs after the cleanups of anything made later; the items it
/// authored go first, since an item keeps its author.
fn remove_account_on_exit(app: &TestApp, id: Uuid) {
    let db = app.db.clone();
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE author_id = $1")
            .bind(id)
            .execute(&db)
            .await;
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
}

/// A signed in user holding `access content`: id, cookies and client address.
/// Removed when the test ends.
async fn requester(app: &TestApp, prefix: &str) -> (Uuid, String, String) {
    let (id, cookies) = common::user_holding(app, prefix, &["access content"]).await;
    remove_account_on_exit(app, id);
    let name: String = sqlx::query_scalar("SELECT name FROM users WHERE id = $1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    (id, cookies, test_ip_for(&name))
}

// -------------------------------------------------------------------------
// Tests
// -------------------------------------------------------------------------

/// 25,000 items run in at most 25 jobs of at most 1,000 rows, and the file
/// holds every id once.
#[test]
fn twenty_five_thousand_rows_run_in_jobs_of_a_thousand() {
    run_test(async {
        let app = field_app();
        let item_type = format!("gbx_big_{}", suffix());
        make_type(app, &item_type).await;
        let (user, cookies, ip) = requester(app, "gbxbig").await;
        seed_items(app, &item_type, 25_000, user, None).await;
        let query_id = format!("gbx_big_{}", suffix());
        register(app, gather_over(&query_id, type_definition(&item_type))).await;
        clean_exports_of(app, &query_id);

        let _serial = serial(app).await;
        let (status, started) = request_export(app, None, &cookies, &ip, &query_id).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        let export_id = started["export_id"].as_str().unwrap().to_string();
        assert!(started["batch_id"].is_string(), "{started}");

        run_to_ready(app, &export_id).await;

        let parts = parts_of(app, &export_id).await;
        let counts: Vec<u64> = parts
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["rows"].as_u64().unwrap())
            .collect();
        println!("rows per job: {counts:?}");
        assert!(counts.len() <= 25, "{} jobs", counts.len());
        assert!(counts.iter().all(|n| *n <= 1000), "{counts:?}");
        assert_eq!(counts.iter().sum::<u64>(), 25_000);

        let (status, _, body) = download(app, None, &cookies, &ip, &export_id).await;
        assert_eq!(status, StatusCode::OK);
        let ids = ids_of(&body);
        assert_eq!(ids.len(), 25_000);
        assert!(ids.windows(2).all(|w| w[0] < w[1]), "ids are not ascending");
        let unique: BTreeSet<&String> = ids.iter().collect();
        assert_eq!(unique.len(), 25_000, "an id appeared twice");
        let seeded: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE type = $1")
            .bind(&item_type)
            .fetch_all(&app.db)
            .await
            .unwrap();
        assert_eq!(seeded.len(), 25_000);
        assert!(seeded.iter().all(|u| unique.contains(&u.to_string())));

        // The tracker reports what was written.
        let batch_id = started["batch_id"].as_str().unwrap();
        let (status, _, body) = call(
            app,
            None,
            &cookies,
            &ip,
            "GET",
            &format!("/api/v1/batch/{batch_id}"),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let tracker: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(tracker["status"], "complete", "{tracker}");
        assert_eq!(tracker["progress"]["total"], 25_000, "{tracker}");
    });
}

/// No statement the executor sends has an `OFFSET`.
#[test]
fn no_statement_of_the_executor_has_an_offset() {
    run_test(async {
        let app = field_app();
        let item_type = format!("gbx_off_{}", suffix());
        make_type(app, &item_type).await;
        let (user, cookies, ip) = requester(app, "gbxoff").await;
        seed_items(app, &item_type, 2_500, user, None).await;
        let query_id = format!("gbx_off_{}", suffix());
        register(app, gather_over(&query_id, type_definition(&item_type))).await;
        clean_exports_of(app, &query_id);

        let _serial = serial(app).await;
        let export_id = request_direct(app, user, &query_id).await;

        let profile = Arc::new(RequestProfile::new(None, true));
        // A job another process holds is drained by it; keep asking until the
        // export is ready.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
        loop {
            Box::pin(profile_scope(
                profile.clone(),
                app.state.cron().drain_gather_export_jobs(),
            ))
            .await
            .unwrap();
            let status: String =
                sqlx::query_scalar("SELECT status FROM gather_export_job WHERE id = $1::uuid")
                    .bind(&export_id)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            if status == "ready" || std::time::Instant::now() > deadline {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let snapshot = profile.snapshot();
        println!("statements recorded: {}", snapshot.statements.len());
        assert!(
            snapshot
                .statements
                .iter()
                .any(|s| s.to_ascii_uppercase().contains("ORDER BY")),
            "the recording saw no window read: {:?}",
            snapshot.statements
        );
        for statement in &snapshot.statements {
            assert!(
                !statement.to_ascii_uppercase().contains("OFFSET"),
                "an OFFSET in: {statement}"
            );
        }
        let status: String =
            sqlx::query_scalar("SELECT status FROM gather_export_job WHERE id = $1::uuid")
                .bind(&export_id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(status, "ready");

        // The download is a statement source of its own.
        let profile = Arc::new(RequestProfile::new(None, true));
        let (status, _, _) = profile_scope(
            profile.clone(),
            download(app, None, &cookies, &ip, &export_id),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let snapshot = profile.snapshot();
        assert!(
            snapshot
                .statements
                .iter()
                .any(|s| s.contains("gather_export_job")),
            "the download recorded no export statement: {:?}",
            snapshot.statements
        );
        for statement in &snapshot.statements {
            assert!(
                !statement.to_ascii_uppercase().contains("OFFSET"),
                "an OFFSET in: {statement}"
            );
        }
    });
}

/// One download, for the requester only; the parts are not under `/files/`.
#[test]
fn the_requester_downloads_once_and_nobody_else_at_all() {
    run_test(async {
        let app = field_app();
        let item_type = format!("gbx_dl_{}", suffix());
        make_type(app, &item_type).await;
        let (user, cookies, ip) = requester(app, "gbxdl").await;
        seed_items(app, &item_type, 30, user, None).await;
        let query_id = format!("gbx_dl_{}", suffix());
        register(app, gather_over(&query_id, type_definition(&item_type))).await;
        clean_exports_of(app, &query_id);
        let (_, other_cookies, other_ip) = requester(app, "gbxother").await;
        let admin_name = format!("gbxadmin_{}", suffix());
        let admin_cookies = app
            .create_and_login_admin(&admin_name, PASSWORD, &format!("{admin_name}@example.com"))
            .await;
        remove_account_on_exit(app, common::user_id_of(app, &admin_name).await);
        let admin_ip = test_ip_for(&admin_name);

        let _serial = serial(app).await;
        let export_id = request_direct(app, user, &query_id).await;
        // A second active export is refused. Another test process's drain
        // may claim this export's job, so hold the job row locked while
        // asking: the export stays active until the lock is released.
        let mut hold = app.db.begin().await.unwrap();
        sqlx::query("SELECT id FROM gather_export_job WHERE id = $1::uuid FOR UPDATE")
            .bind(&export_id)
            .fetch_one(&mut *hold)
            .await
            .unwrap();
        let (status, _) = request_export(app, None, &cookies, &ip, &query_id).await;
        hold.commit().await.unwrap();
        assert_eq!(status, StatusCode::CONFLICT);
        run_to_ready(app, &export_id).await;

        let parts = parts_of(app, &export_id).await;
        let uri = parts[0]["uri"].as_str().unwrap().to_string();
        let path = uri.strip_prefix("local://").unwrap();
        let (status, _, _) = call(app, None, &cookies, &ip, "GET", &format!("/files/{path}")).await;
        assert!(!status.is_success(), "/files/ served a part: {status}");

        for phase in ["before", "after"] {
            for (who, c, i) in [
                ("other user", &other_cookies, &other_ip),
                ("administrator", &admin_cookies, &admin_ip),
            ] {
                let (status, _, _) = download(app, None, c, i, &export_id).await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{who} {phase} the download");
            }
            if phase == "before" {
                let (status, headers, body) = download(app, None, &cookies, &ip, &export_id).await;
                assert_eq!(status, StatusCode::OK);
                let cache = headers[header::CACHE_CONTROL].to_str().unwrap();
                assert!(cache.contains("no-store"), "{cache}");
                assert!(
                    headers[header::CONTENT_DISPOSITION]
                        .to_str()
                        .unwrap()
                        .starts_with("attachment")
                );
                assert_eq!(ids_of(&body).len(), 30);
            }
        }
        let (status, _, _) = download(app, None, &cookies, &ip, &export_id).await;
        assert_eq!(status, StatusCode::GONE);
        assert!(!app.state.files().storage().exists(&uri).await.unwrap());
    });
}

/// Item access and field access hold per row, as the requester.
#[test]
fn rows_are_checked_for_item_and_field_access_as_the_requester() {
    run_test(async {
        let app = field_app();
        // `person` is the one type the reference plugin governs, so it is
        // shared: hold it against another process of this binary, whose copy
        // of this test would otherwise remove the type (when it made it) in
        // the middle of this one's items. Taken before the restoration is
        // registered, so it is released after it.
        common::hold_across_processes(&app.db, "item_type:person").await;
        app.restore_content_type_on_exit("person").await;
        sqlx::query(
            "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
             VALUES ('person', 'Person', '', true, 'Name', 'gbx_test', '{\"fields\": []}'::jsonb) \
             ON CONFLICT (type) DO NOTHING",
        )
        .execute(&app.db)
        .await
        .unwrap();
        app.state
            .content_types()
            .replace("person", "Person", None, json!({ "fields": [] }))
            .await
            .ok();
        let marker = format!("GBX-{}", suffix());
        let (me, cookies, ip) = requester(app, "gbxacc").await;
        let (stranger, _) = common::user_holding(app, "gbxstr", &["access content"]).await;
        remove_account_on_exit(app, stranger);
        let admin = UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()]);
        let mut made = Vec::new();
        for (label, status, author) in [
            ("published", 1, stranger),
            ("strangers-draft", 0, stranger),
            ("my-draft", 0, me),
        ] {
            let item = app
                .state
                .items()
                .create(
                    CreateItem {
                        item_type: "person".to_string(),
                        title: format!("{marker} {label}"),
                        author_id: author,
                        status: Some(status),
                        promote: Some(0),
                        sticky: Some(0),
                        fields: Some(
                            json!({ "ssn": format!("ssn-{marker}"), "bio": format!("bio-{marker}") }),
                        ),
                        stage_id: Some(LIVE_STAGE_ID),
                        language: Some("en".to_string()),
                        log: None,
                    },
                    &admin,
                )
                .await
                .expect("create");
            made.push((label, item.id));
            let items = app.state.items().clone();
            let id = item.id;
            let admin = admin.clone();
            defer_cleanup(move || async move {
                let _ = items.delete(id, &admin).await;
            });
        }
        let query_id = format!("gbx_acc_{}", suffix());
        let mut definition = type_definition("person");
        definition.filters = vec![QueryFilter {
            table_alias: None,
            field: "title".to_string(),
            operator: FilterOperator::Contains,
            value: FilterValue::String(marker.clone()),
            exposed: false,
            exposed_label: None,
            widget: Default::default(),
        }];
        register(app, gather_over(&query_id, definition)).await;
        clean_exports_of(app, &query_id);

        // What the gather page shows this viewer.
        let user = trovato_kernel::models::User::find_by_id(&app.db, me)
            .await
            .unwrap()
            .unwrap();
        let viewer = app
            .state
            .permissions()
            .user_context_fresh(&user)
            .await
            .unwrap();
        let page = app
            .state
            .gather()
            .execute_with_stages(
                &query_id,
                1,
                Default::default(),
                &[LIVE_STAGE_ID],
                &QueryContext {
                    current_user_id: Some(me),
                    viewer: Some(viewer),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        let page_ids: BTreeSet<String> = page
            .items
            .iter()
            .map(|r| r["id"].as_str().unwrap().to_string())
            .collect();

        let _serial = serial(app).await;
        let (status, started) = request_export(app, None, &cookies, &ip, &query_id).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        let export_id = started["export_id"].as_str().unwrap().to_string();
        run_to_ready(app, &export_id).await;
        let (status, _, body) = download(app, None, &cookies, &ip, &export_id).await;
        assert_eq!(status, StatusCode::OK);
        let exported: BTreeSet<String> = ids_of(&body).into_iter().collect();

        let id_of = |label: &str| {
            made.iter()
                .find(|(l, _)| *l == label)
                .unwrap()
                .1
                .to_string()
        };
        assert!(exported.contains(&id_of("published")));
        assert!(
            !exported.contains(&id_of("strangers-draft")),
            "another author's draft was exported"
        );
        assert_eq!(exported, page_ids, "the export follows the page's rule");
        assert!(
            !body.contains(&format!("ssn-{marker}")),
            "a denied field leaked: {body}"
        );
        assert!(
            body.contains(&format!("bio-{marker}")),
            "an allowed field is missing"
        );
    });
}

/// An export on one site holds that site's rows only, and another site's host
/// does not know it.
#[test]
fn an_export_never_crosses_sites() {
    run_test(async {
        let app = host_app();
        let item_type = format!("gbx_ten_{}", suffix());
        make_type(app, &item_type).await;
        let admin_name = format!("gbxten_{}", suffix());
        app.create_test_admin(&admin_name, PASSWORD, &format!("{admin_name}@example.com"))
            .await;
        let owner: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&admin_name)
            .fetch_one(&app.db)
            .await
            .unwrap();
        remove_account_on_exit(app, owner);
        let (host_a, tenant_a) = seed_site(app, "gbxa", owner).await;
        let (host_b, tenant_b) = seed_site(app, "gbxb", owner).await;
        let author_a = app.account_on(tenant_a, owner).await;
        let author_b = app.account_on(tenant_b, owner).await;
        seed_items(app, &item_type, 40, author_a, Some(tenant_a)).await;
        seed_items(app, &item_type, 25, author_b, Some(tenant_b)).await;
        let ids_b: BTreeSet<String> =
            sqlx::query_scalar::<_, Uuid>("SELECT id FROM item WHERE type = $1 AND tenant_id = $2")
                .bind(&item_type)
                .bind(tenant_b)
                .fetch_all(&app.db)
                .await
                .unwrap()
                .into_iter()
                .map(|u| u.to_string())
                .collect();
        let query_id = format!("gbx_ten_{}", suffix());
        register(app, gather_over(&query_id, type_definition(&item_type))).await;
        clean_exports_of(app, &query_id);

        let cookies_a = login_on(app, &host_a, &admin_name).await;
        let cookies_b = login_on(app, &host_b, &admin_name).await;
        let ip = test_ip_for(&admin_name);
        let _serial = serial(app).await;
        let (status, started) =
            request_export(app, Some(&host_a), &cookies_a, &ip, &query_id).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        let export_id = started["export_id"].as_str().unwrap().to_string();
        run_to_ready(app, &export_id).await;

        let (status, _, _) = download(app, Some(&host_b), &cookies_b, &ip, &export_id).await;
        assert_eq!(
            status,
            StatusCode::NOT_FOUND,
            "site B knows site A's export"
        );
        let (status, _, body) = download(app, Some(&host_a), &cookies_a, &ip, &export_id).await;
        assert_eq!(status, StatusCode::OK);
        let ids = ids_of(&body);
        assert_eq!(ids.len(), 40);
        assert!(ids.iter().all(|id| !ids_b.contains(id)), "a site B row");
    });
}

/// A job delivered twice leaves every row once.
#[test]
fn a_job_delivered_twice_writes_its_rows_once() {
    run_test(async {
        let app = field_app();
        let item_type = format!("gbx_dup_{}", suffix());
        make_type(app, &item_type).await;
        let (user, cookies, ip) = requester(app, "gbxdup").await;
        seed_items(app, &item_type, 2_300, user, None).await;
        let query_id = format!("gbx_dup_{}", suffix());
        register(app, gather_over(&query_id, type_definition(&item_type))).await;
        clean_exports_of(app, &query_id);

        let _serial = serial(app).await;
        let export_id = request_direct(app, user, &query_id).await;
        // The same payload, delivered again.
        sqlx::query(
            "INSERT INTO plugin_queue (plugin_name, queue_name, payload, created_at, priority, next_attempt_at, tenant_id) \
             SELECT plugin_name, queue_name, payload, created_at, priority, next_attempt_at, tenant_id \
             FROM plugin_queue WHERE plugin_name = '__kernel_gather_export' AND payload->>'export_id' = $1",
        )
        .bind(&export_id)
        .execute(&app.db)
        .await
        .unwrap();
        run_to_ready(app, &export_id).await;
        // Leftover duplicates drain to nothing.
        app.state.cron().drain_gather_export_jobs().await.unwrap();

        let (status, _, body) = download(app, None, &cookies, &ip, &export_id).await;
        assert_eq!(status, StatusCode::OK);
        let ids = ids_of(&body);
        assert_eq!(ids.len(), 2_300);
        assert_eq!(ids.iter().collect::<BTreeSet<_>>().len(), 2_300);
    });
}

/// An undownloaded export past its expiry loses its parts and answers 410.
#[test]
fn an_expired_export_is_swept() {
    run_test(async {
        let app = field_app();
        let item_type = format!("gbx_exp_{}", suffix());
        make_type(app, &item_type).await;
        let (user, cookies, ip) = requester(app, "gbxexp").await;
        seed_items(app, &item_type, 20, user, None).await;
        let query_id = format!("gbx_exp_{}", suffix());
        register(app, gather_over(&query_id, type_definition(&item_type))).await;
        clean_exports_of(app, &query_id);

        let _serial = serial(app).await;
        let (status, started) = request_export(app, None, &cookies, &ip, &query_id).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{started}");
        let export_id = started["export_id"].as_str().unwrap().to_string();
        run_to_ready(app, &export_id).await;
        let parts = parts_of(app, &export_id).await;
        let uri = parts[0]["uri"].as_str().unwrap().to_string();
        assert!(app.state.files().storage().exists(&uri).await.unwrap());

        sqlx::query(
            "UPDATE gather_export_job SET expires_at = now() - interval '1 hour' WHERE id = $1::uuid",
        )
        .bind(&export_id)
        .execute(&app.db)
        .await
        .unwrap();
        let swept = app.state.cron().sweep_gather_exports().await.unwrap();
        assert!(swept >= 1, "swept {swept}");
        assert!(!app.state.files().storage().exists(&uri).await.unwrap());
        let (status, _, _) = download(app, None, &cookies, &ip, &export_id).await;
        assert_eq!(status, StatusCode::GONE);
    });
}

// -------------------------------------------------------------------------
// Sites
// -------------------------------------------------------------------------

/// A site made through the production service, with its host; removed with
/// the test.
async fn seed_site(app: &TestApp, label: &str, owner: Uuid) -> (String, Uuid) {
    let machine_name = format!("{label}-{}", suffix());
    let created = trovato_kernel::services::tenant_service::create_site(
        &app.db,
        label,
        &machine_name,
        owner,
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create site");
    let tenant = created.tenant.id;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM gather_export_job WHERE tenant_id = $1",
            "DELETE FROM config_stage_association WHERE target_revision_id IN \
             (SELECT id FROM config_revision WHERE tenant_id = $1)",
            "DELETE FROM config_revision WHERE tenant_id = $1",
            "DELETE FROM gather_query WHERE tenant_id = $1",
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM item_embed_status WHERE item_id IN (SELECT id FROM item WHERE tenant_id = $1)",
            "DELETE FROM url_alias WHERE tenant_id = $1",
            "DELETE FROM redirect WHERE tenant_id = $1",
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM item_revision WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
        }
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
    });
    let host = created.primary_domain.expect("a primary domain");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(&host).map(|t| t.id) != Some(tenant) {
        assert!(std::time::Instant::now() < deadline, "{host} never routed");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    (host, tenant)
}

async fn login_on(app: &TestApp, host: &str, name: &str) -> String {
    app.put_account_on_host(name, host).await;
    app.state.lockout().clear_all(name).await.ok();
    let ip = test_ip_for(name);
    app.state.rate_limiter().reset("login", &ip).await.ok();
    let response = app
        .request(
            Request::post("/user/login/json")
                .header("content-type", "application/json")
                .header("x-forwarded-for", &ip)
                .header(header::HOST, host)
                .body(Body::from(
                    json!({ "username": name, "password": PASSWORD }).to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK, "login on {host}");
    common::extract_cookies(&response)
}

/// Start an export through the executor, as the route does but without the
/// route's drain nudge, so the test decides when the queue runs.
async fn request_direct(app: &TestApp, user_id: Uuid, query_id: &str) -> String {
    let user = trovato_kernel::models::User::find_by_id(&app.db, user_id)
        .await
        .unwrap()
        .unwrap();
    let viewer = app
        .state
        .permissions()
        .user_context_fresh(&user)
        .await
        .unwrap();
    let requested = app
        .state
        .gather_export()
        .request(&viewer, query_id)
        .await
        .unwrap_or_else(|e| panic!("the export was refused: {e:?}"));
    requested.export_id.to_string()
}

/// Install the query listener the statement recording of
/// `no_statement_of_the_executor_has_an_offset` needs: the binary's one global
/// subscriber, installed before any app is built ([`field_app`] and
/// [`host_app`] call this first).
fn install_query_listener() {
    static SUBSCRIBER: std::sync::Once = std::sync::Once::new();
    SUBSCRIBER.call_once(|| {
        use tracing_subscriber::layer::SubscriberExt;
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry()
                .with(trovato_kernel::telemetry::query_listener::query_listener()),
        )
        .expect("this file installs the only subscriber");
    });
}

/// Take the file's turn, from a test's first export request to the end of its
/// body: the drain claims every export job in the database, and a test must
/// drain only its own. It covers the export, the download and the assertions
/// on them, never the seeding: the tests are charged their wait for this lock
/// (four run at once), and seeding a test's own rows under it made every other
/// test wait out the seed. Measured with four at once, the longest wait is
/// under 5 s (the 25,000 row export, about 7 s, is the longest hold); what made
/// the 25,000 row tests slow was their seed, not the lock ([`seed_rows`]).
///
/// [`SERIAL`] makes the turn exclusive inside this process, and an advisory
/// lock, released as the body's cleanups begin (before any of the test's
/// own, which were registered earlier), makes it exclusive against another process of this binary on
/// the same database (the flake gate's two copies): without it, the other
/// process's drain could claim and finish this test's export in the moment
/// between its creation and the test's next step.
///
/// The turn also outlasts the drains its export requests started: the export
/// route spawns one that nobody joins, and seeing the export ready does not
/// mean that drain has made its last claim. Released while it still ran, it
/// could claim the next turn's job. Its task holds a clone of the app's cron
/// service, so the turn's last cleanup before the release waits until the
/// clones are back to their count when the turn began (no drain of this file
/// running then, since every earlier turn waited out its own).
async fn serial(app: &TestApp) -> tokio::sync::MutexGuard<'static, ()> {
    let guard = SERIAL.lock().await;
    common::hold_across_processes(&app.db, "gather_batch_test export turn").await;
    let cron = Arc::clone(app.state.cron());
    let idle = Arc::strong_count(&cron);
    defer_cleanup(move || async move {
        // Only to catch a hung drain: a drain stops once the queue is empty.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
        while Arc::strong_count(&cron) > idle && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    });
    guard
}

/// A requester who may see nothing of a large table does not make one job scan
/// it: each job reads at most ten windows, writes a short part and moves the
/// cursor on.
#[test]
fn a_requester_who_sees_nothing_gets_short_parts_and_a_moving_cursor() {
    run_test(async {
        let app = field_app();
        let item_type = format!("gbx_none_{}", suffix());
        make_type(app, &item_type).await;
        let (user, _cookies, _ip) = requester(app, "gbxnone").await;
        // Unpublished, by nobody the requester is.
        seed_rows(app, &item_type, 25_000, Uuid::nil(), None, 0, "Hidden").await;
        let query_id = format!("gbx_none_{}", suffix());
        register(app, gather_over(&query_id, type_definition(&item_type))).await;
        clean_exports_of(app, &query_id);

        let _serial = serial(app).await;
        let export_id = request_direct(app, user, &query_id).await;
        run_to_ready(app, &export_id).await;
        let (rows, skipped, parts): (i64, i64, Value) = sqlx::query_as(
            "SELECT rows, skipped, parts FROM gather_export_job WHERE id = $1::uuid",
        )
        .bind(&export_id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(rows, 0);
        assert_eq!(skipped, 25_000);
        let scanned: Vec<u64> = parts
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["skipped"].as_u64().unwrap())
            .collect();
        println!("rows scanned per job: {scanned:?}");
        assert_eq!(scanned, vec![10_000, 10_000, 5_000]);
    });
}

/// An account that is deleted while its export waits leaves a row nobody can
/// download from and the sweep still deletes the parts.
#[test]
fn a_deleted_requester_leaves_nothing_to_download_and_the_parts_are_swept() {
    run_test(async {
        let app = field_app();
        let item_type = format!("gbx_del_{}", suffix());
        make_type(app, &item_type).await;
        let (user, _cookies, _ip) = requester(app, "gbxdel").await;
        seed_items(app, &item_type, 10, Uuid::nil(), None).await;
        let query_id = format!("gbx_del_{}", suffix());
        register(app, gather_over(&query_id, type_definition(&item_type))).await;
        clean_exports_of(app, &query_id);

        let _serial = serial(app).await;
        let export_id = request_direct(app, user, &query_id).await;
        run_to_ready(app, &export_id).await;
        let parts = parts_of(app, &export_id).await;
        let uri = parts[0]["uri"].as_str().unwrap().to_string();
        assert!(app.state.files().storage().exists(&uri).await.unwrap());

        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(user)
            .execute(&app.db)
            .await
            .unwrap();
        let owner: Option<Uuid> =
            sqlx::query_scalar("SELECT owner_id FROM gather_export_job WHERE id = $1::uuid")
                .bind(&export_id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(owner, None, "the row must outlive its requester");

        sqlx::query(
            "UPDATE gather_export_job SET expires_at = now() - interval '1 hour' WHERE id = $1::uuid",
        )
        .bind(&export_id)
        .execute(&app.db)
        .await
        .unwrap();
        app.state.cron().sweep_gather_exports().await.unwrap();
        assert!(!app.state.files().storage().exists(&uri).await.unwrap());
    });
}

/// A cancelled export whose tracker the owner then deleted stays cancelled and
/// cannot be downloaded.
#[test]
fn a_cancelled_export_stays_cancelled_when_its_tracker_is_deleted() {
    run_test(async {
        let app = field_app();
        let item_type = format!("gbx_can_{}", suffix());
        make_type(app, &item_type).await;
        let (user, cookies, ip) = requester(app, "gbxcan").await;
        seed_items(app, &item_type, 10, user, None).await;
        let query_id = format!("gbx_can_{}", suffix());
        register(app, gather_over(&query_id, type_definition(&item_type))).await;
        clean_exports_of(app, &query_id);

        let _serial = serial(app).await;
        let export_id = request_direct(app, user, &query_id).await;
        let batch_id: Uuid =
            sqlx::query_scalar("SELECT batch_id FROM gather_export_job WHERE id = $1::uuid")
                .bind(&export_id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        app.state.batch().cancel(batch_id).await.unwrap();
        app.state.batch().delete(batch_id).await.unwrap();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(300);
        loop {
            app.state.cron().drain_gather_export_jobs().await.unwrap();
            let status: String =
                sqlx::query_scalar("SELECT status FROM gather_export_job WHERE id = $1::uuid")
                    .bind(&export_id)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            if status == "cancelled" {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline && status != "ready",
                "the export went on: {status}"
            );
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        let (status, _, _) = download(app, None, &cookies, &ip, &export_id).await;
        assert_eq!(status, StatusCode::GONE);
    });
}

/// A gather with fields named like item columns is exported: every item once,
/// in the order of its own id, with the values the gather asked for under the
/// names it gave them.
#[test]
fn a_gather_with_fields_named_like_item_columns_is_exported() {
    run_test(async {
        let app = field_app();
        let item_type = format!("gbx_ref_{}", suffix());
        make_type(app, &item_type).await;
        let (user, cookies, ip) = requester(app, "gbxref").await;
        seed_items(app, &item_type, 3, user, None).await;

        sqlx::query(
            "UPDATE item SET fields = jsonb_build_object('kept', title, 'type', 'mine') \
             WHERE type = $1",
        )
        .bind(&item_type)
        .execute(&app.db)
        .await
        .unwrap();
        let titles: Vec<String> =
            sqlx::query_scalar("SELECT title FROM item WHERE type = $1 ORDER BY id")
                .bind(&item_type)
                .fetch_all(&app.db)
                .await
                .unwrap();
        assert_eq!(titles.len(), 3);
        let mut shadowing = type_definition(&item_type);
        shadowing.fields = serde_json::from_value(json!([
            {"field_name": "fields.kept", "label": "id"},
            {"field_name": "fields.type"},
            {"field_name": "fields.none", "label": "author_id"}
        ]))
        .unwrap();
        let query_id = format!("gbx_shadow_{}", suffix());
        register(app, gather_over(&query_id, shadowing)).await;
        clean_exports_of(app, &query_id);
        let _serial = serial(app).await;
        let (status, body) = request_export(app, None, &cookies, &ip, &query_id).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{body}");
        let export_id = body["export_id"].as_str().expect("an id").to_string();
        run_to_ready(app, &export_id).await;
        let (status, _, body) = download(app, None, &cookies, &ip, &export_id).await;
        assert_eq!(status, StatusCode::OK);
        let rows: Vec<Value> = body
            .lines()
            .map(|line| serde_json::from_str(line).expect("a JSON line"))
            .collect();
        let want: Vec<Value> = titles
            .iter()
            .map(|title| json!({"id": title, "type": "mine", "author_id": null}))
            .collect();
        assert_eq!(rows, want);
    });
}

/// The accounts a test of this file makes are gone when it ends, with the
/// items they authored: the suite runs twice against one database.
#[test]
fn the_accounts_a_test_makes_are_removed_when_it_ends() {
    let made: Arc<std::sync::Mutex<Option<(Uuid, String)>>> = Arc::default();
    let record = made.clone();
    run_test(async move {
        let app = field_app();
        let item_type = format!("gbx_acct_{}", suffix());
        make_type(app, &item_type).await;
        let (user, _cookies, _ip) = requester(app, "gbxacct").await;
        // Written directly, not by `seed_items`, whose own cleanup would
        // remove them first: here only the account's cleanup removes them.
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, language) \
             SELECT gen_random_uuid(), $1, 'Row ' || n, $2, 1, 1700000000 + n, 1700000000 + n, \
                    '{}'::jsonb, 'en' FROM generate_series(1, 5) n",
        )
        .bind(&item_type)
        .bind(user)
        .execute(&app.db)
        .await
        .expect("the account's items");
        *record.lock().unwrap() = Some((user, item_type));
    });
    let (user, item_type) = made.lock().unwrap().take().expect("the first part ran");
    run_test(async move {
        let app = field_app();
        let accounts: i64 = sqlx::query_scalar("SELECT count(*) FROM users WHERE id = $1")
            .bind(user)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(accounts, 0, "the requester's account outlived its test");
        let items: i64 = sqlx::query_scalar("SELECT count(*) FROM item WHERE type = $1")
            .bind(&item_type)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(items, 0, "the test's items outlived it");
    });
}
