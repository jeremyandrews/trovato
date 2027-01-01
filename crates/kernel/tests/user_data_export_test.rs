#![allow(clippy::unwrap_used, clippy::expect_used)]
//! "Download my data": what the export contains, and whose data it cannot contain.
//!
//! Two claims are worth a test rather than a comment. The document holds the
//! caller's own profile, items, comments and session metadata; and **it cannot
//! contain another account's anything**, which is the failure mode that would turn
//! a privacy feature into a disclosure one.
//!
//! Fixtures carry a UUID suffix, and the rate limiter is keyed on the account, so
//! these pass under default parallelism and again on a database they have already
//! run against.
//!
//! Requires Postgres + Redis (the shared `TestApp`).

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, run_test, shared_app};
use uuid::Uuid;

async fn body_text(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
}

/// An account with one item and one comment, and its session cookies.
struct Author {
    id: Uuid,
    username: String,
    cookies: String,
    item_title: String,
    comment_body: String,
}

async fn seed_author(app: &TestApp, label: &str) -> Author {
    let username = format!("{label}_{}", Uuid::now_v7().simple());
    app.create_test_user(
        &username,
        "test-password-123",
        &format!("{username}@example.com"),
    )
    .await;

    let id: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
        .bind(&username)
        .fetch_one(&app.db)
        .await
        .expect("the account must exist");

    let state = app.state.clone();
    common::defer_cleanup(move || async move {
        cleanup_owner(&state, id).await;
    });
    let cookies = app.login(&username, "test-password-123").await;
    app.ensure_conference_type().await;

    let item_title = format!("Item by {username}");
    let item_id = Uuid::now_v7();
    let now = chrono::Utc::now().timestamp();
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, promote, \
         sticky, fields, language) \
         VALUES ($1, 'conference', $2, $3, 1, $4, $4, 0, 0, $5, 'en')",
    )
    .bind(item_id)
    .bind(&item_title)
    .bind(id)
    .bind(now)
    .bind(serde_json::json!({"field_city": "Trento"}))
    .execute(&app.db)
    .await
    .expect("insert item");

    let comment_body = format!("Comment by {username}");
    common::comments::Seed {
        created: now,
        ..common::comments::Seed::new(item_id, id, &comment_body)
    }
    .store(&app.db)
    .await;

    // A session index entry. The registry is normally written by the session
    // middleware, which needs a ConnectInfo the oneshot test transport does not
    // supply, so the fixture writes it through the registry's own API rather than
    // asserting nothing about sessions at all.
    app.state
        .session_registry()
        .observe(
            id,
            Uuid::now_v7(),
            &format!("session-{}", Uuid::now_v7().simple()),
            "203.0.113.7",
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 \
             (KHTML, like Gecko) Chrome/120.0.0.0 Safari/537.36",
            false,
            now,
        )
        .await
        .expect("index a session");

    Author {
        id,
        username,
        cookies,
        item_title,
        comment_body,
    }
}

async fn cleanup(app: &TestApp, author: &Author) {
    cleanup_owner(&app.state, author.id).await;
}

async fn cleanup_owner(state: &trovato_kernel::state::AppState, id: Uuid) {
    state
        .session_registry()
        .revoke_all_except(id, None)
        .await
        .unwrap();
    for query in [
        "DELETE FROM file_managed WHERE owner_id=$1",
        common::comments::REMOVE_BY,
        "DELETE FROM item WHERE author_id=$1",
        "DELETE FROM users WHERE id=$1",
    ] {
        sqlx::query(query)
            .bind(id)
            .execute(state.db())
            .await
            .unwrap();
    }
}

/// Reset the account's export bucket, so a test is never limited by an earlier one.
async fn allow_export(app: &TestApp, user_id: Uuid) {
    let _ = app
        .state
        .rate_limiter()
        .reset("data_export", &user_id.to_string())
        .await;
}

async fn fetch_export(app: &TestApp, author: &Author) -> axum::response::Response {
    allow_export(app, author.id).await;
    app.request_with_cookies(
        Request::get("/user/data-export.json")
            .body(Body::empty())
            .unwrap(),
        &author.cookies,
    )
    .await
}

/// The document has the shape it promises, and holds the caller's own content.
#[test]
fn the_export_holds_the_accounts_profile_items_and_comments() {
    run_test(async {
        let app = shared_app().await;
        let author = seed_author(app, "exp").await;
        // Words of theirs for an item of somebody else's.
        let other = seed_author(app, "expother").await;
        let translated: Uuid = sqlx::query_scalar("SELECT id FROM item WHERE title = $1")
            .bind(&other.item_title)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let words = common::translate(
            &app.db,
            translated,
            "it",
            "Parole mie",
            serde_json::json!({"field_city": "Rovereto"}),
        )
        .await;
        sqlx::query("UPDATE item SET author_id = $2 WHERE id = $1")
            .bind(words)
            .bind(author.id)
            .execute(&app.db)
            .await
            .unwrap();

        let response = fetch_export(app, &author).await;
        assert_eq!(response.status(), StatusCode::OK);

        let disposition = response
            .headers()
            .get("content-disposition")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_string();
        assert!(
            disposition.starts_with("attachment; filename=\""),
            "the export must download rather than render, got: {disposition}"
        );
        assert!(
            disposition.contains("trovato-data-"),
            "the filename must be recognizable, got: {disposition}"
        );
        assert_eq!(
            response
                .headers()
                .get("cache-control")
                .and_then(|v| v.to_str().ok()),
            Some("no-store, private"),
            "a personal document must not be cached"
        );

        let body = body_text(response).await;
        let export: serde_json::Value =
            serde_json::from_str(&body).expect("the export must be JSON");

        assert_eq!(export["export_format"], "trovato-data-export-2");
        let mine = export["items"].as_array().unwrap();
        let mine = mine.iter().find(|i| i["name"] == "Parole mie");
        let mine = mine.expect("the words they wrote for another's item");
        let original = mine["trovato:translation_of"].as_str().unwrap();
        assert!(original.ends_with(&format!("/item/{translated}")), "{mine}");
        assert_eq!(mine["trovato:fields"]["field_city"], "Rovereto");
        assert_eq!(export["account"]["username"], author.username);
        assert_eq!(export["account"]["id"], author.id.to_string());
        assert!(
            export["site"]["exported_at"].is_i64(),
            "the export must say when it was made"
        );

        let items = export["items"].as_array().expect("items must be an array");
        // Beside the words above.
        let items: Vec<_> = items
            .iter()
            .filter(|i| i["trovato:translation_of"].is_null())
            .collect();
        assert_eq!(items.len(), 1, "the one authored item must be present");
        assert_eq!(items[0]["name"], author.item_title);
        assert_eq!(
            items[0]["trovato:fields"]["field_city"], "Trento",
            "an item's fields must be exported, not just its title"
        );

        let comments = export["comments"]
            .as_array()
            .expect("comments must be an array");
        assert_eq!(comments.len(), 1);
        assert!(
            comments[0]["content"]
                .as_str()
                .is_some_and(|c| c.contains(&author.comment_body))
        );
        assert_eq!(
            comments[0]["trovato:status"], "Published",
            "a comment's status must be the label, not the raw number"
        );

        // Session metadata, and only metadata. The token is what would let whoever
        // reads the file be that session, so its absence is the assertion that
        // matters.
        let sessions = export["sessions"]
            .as_array()
            .expect("sessions must be an array");
        assert!(
            !sessions.is_empty(),
            "the indexed session must appear in the export"
        );
        // Two: the one of the fixture, and the author's own sign in, which came
        // from a client that did not name itself.
        let mut devices: Vec<&str> = sessions
            .iter()
            .map(|session| session["device_name"].as_str().unwrap_or_default())
            .collect();
        devices.sort_unstable();
        assert_eq!(devices.len(), 2, "{sessions:?}");
        assert!(
            devices[0].contains("Chrome") && devices[1] == "Unknown device",
            "the device name must be readable, got: {devices:?}"
        );
        for session in sessions {
            assert!(session["last_seen"].is_i64());
            assert!(session["created_at"].is_i64());
            assert!(
                session.get("session_id").is_none() && session.get("token").is_none(),
                "no session token may appear in the export: {session}"
            );
        }

        assert!(
            !body.contains("203.0.113.7"),
            "a session's IP is the rate limiter's business, not the export's"
        );

        // And the file says what it does not contain.
        let not_included = export["not_included"]
            .as_array()
            .expect("not_included must be an array");
        assert!(
            not_included
                .iter()
                .any(|s| s.as_str().unwrap_or_default().contains("reading history")),
            "the file must say viewed content is absent"
        );

        cleanup(app, &author).await;
    });
}

/// **Another account's data cannot appear.** The one failure that would make this a
/// disclosure feature rather than a privacy one.
#[test]
fn one_accounts_export_contains_nothing_of_anothers() {
    run_test(async {
        let app = shared_app().await;
        let mine = seed_author(app, "expmine").await;
        let theirs = seed_author(app, "exptheirs").await;

        let body = body_text(fetch_export(app, &mine).await).await;

        assert!(
            body.contains(&mine.item_title),
            "my own item must be in my export"
        );
        for foreign in [
            theirs.username.as_str(),
            theirs.item_title.as_str(),
            theirs.comment_body.as_str(),
            &theirs.id.to_string(),
        ] {
            assert!(
                !body.contains(foreign),
                "another account's data must not appear in my export: {foreign}"
            );
        }

        // And symmetrically, so the test is not passing by accident of ordering.
        let their_body = body_text(fetch_export(app, &theirs).await).await;
        assert!(their_body.contains(&theirs.item_title));
        assert!(!their_body.contains(&mine.item_title));

        cleanup(app, &mine).await;
        cleanup(app, &theirs).await;
    });
}

/// A second download inside the hour is refused, with a Retry-After.
#[test]
fn a_second_export_inside_the_hour_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let author = seed_author(app, "explimit").await;

        let first = fetch_export(app, &author).await;
        assert_eq!(first.status(), StatusCode::OK);

        // Deliberately not resetting the bucket this time.
        let second = app
            .request_with_cookies(
                Request::get("/user/data-export.json")
                    .body(Body::empty())
                    .unwrap(),
                &author.cookies,
            )
            .await;
        assert_eq!(
            second.status(),
            StatusCode::TOO_MANY_REQUESTS,
            "the second download inside the hour must be refused"
        );
        assert!(
            second.headers().contains_key("retry-after"),
            "a refusal must say when to come back"
        );

        cleanup(app, &author).await;
    });
}

/// An anonymous visitor is refused rather than handed a document.
#[test]
fn an_anonymous_visitor_cannot_download_an_export() {
    run_test(async {
        let app = shared_app().await;

        let response = app
            .request(
                Request::get("/user/data-export.json")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;

        // Refused as nobody: `401` to a script (a browser is shown the
        // access-denied page with the login form), and no document.
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert!(response.headers().get("content-disposition").is_none());
    });
}

/// The profile page offers the download and says what is not in it.
#[test]
fn the_profile_page_offers_the_download_and_states_the_exclusions() {
    run_test(async {
        let app = shared_app().await;
        let author = seed_author(app, "expprofile").await;

        let response = app
            .request_with_cookies(
                Request::get("/user/profile").body(Body::empty()).unwrap(),
                &author.cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let html = body_text(response).await;

        assert!(
            html.contains("/user/data-export"),
            "the profile page must link to the export"
        );
        assert!(
            html.contains("Not included:") && html.contains("reading history"),
            "the page must say what is not in the export, got: {html}"
        );
        assert!(
            html.contains("One archive request per hour"),
            "the page must say the limit before someone hits it"
        );

        cleanup(app, &author).await;
    });
}

/// The page is safe to refresh and the request needs its signed form.
#[test]
fn export_page_offers_a_request_without_creating_a_job() {
    run_test(async {
        let app = shared_app().await;
        let author = seed_author(app, "exppage").await;
        let page = app
            .request_with_cookies(
                Request::get("/user/data-export")
                    .body(Body::empty())
                    .unwrap(),
                &author.cookies,
            )
            .await;
        assert_eq!(page.status(), StatusCode::OK);
        let html = body_text(page).await;
        assert!(html.contains("Request archive"));
        assert!(html.contains("_form_build_id"));
        let refused = app
            .request_with_cookies(
                Request::post("/user/data-export")
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::empty())
                    .unwrap(),
                &author.cookies,
            )
            .await;
        assert!(!refused.status().is_success() && !refused.status().is_redirection());
        let count: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM data_export_job WHERE user_id = $1")
                .bind(author.id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(count, 0);
        cleanup(app, &author).await;
    });
}

#[path = "common/fake_s3.rs"]
mod fake_s3;

async fn post_request(app: &TestApp, author: &Author) -> axum::response::Response {
    let get = Request::get("/user/data-export")
        .body(Body::empty())
        .unwrap();
    let html = body_text(app.request_with_cookies(get, &author.cookies).await).await;
    let fields = common::form_fields(&html, "data_export");
    app.request_with_cookies(
        Request::post("/user/data-export")
            .header("content-type", "application/x-www-form-urlencoded")
            .body(Body::from(fields))
            .unwrap(),
        &author.cookies,
    )
    .await
}

async fn archive_round_trip(s3: bool) {
    use sha2::{Digest, Sha256};
    use std::io::{Cursor, Read};
    use trovato_kernel::file::{S3Config, StorageConfig};
    use trovato_kernel::services::data_export::ArchiveWorker;

    trovato_test_utils::env::load_dotenv();
    // Initialize the shared fixture's once-only migration on its own database.
    common::ensure_database_migrated(&trovato_test_utils::env::database_url()).await;
    let db = trovato_test_utils::ScratchDb::create("export").await;
    trovato_kernel::db::run_migrations(db.pool()).await.unwrap();
    let tmp = tempfile::tempdir().unwrap();
    // Boxed: the app builder's future is large, and held in this test's own
    // future it overflows the test thread's 2 MiB stack in a debug build.
    let app = Box::pin(TestApp::with_config(|config| {
        config.database_url = db.url();
        config.uploads_dir = tmp.path().into();
        config.smtp_host = Some("localhost".into());
        config.runtime.data_export_part_max_bytes = 8192;
        if s3 {
            let (endpoint, bucket) = std::env::var("TROVATO_TEST_S3_ENDPOINT")
                .ok()
                .zip(std::env::var("TROVATO_TEST_S3_BUCKET").ok())
                .unwrap_or_else(|| fake_s3::ensure("export-test"));
            config.file_storage = StorageConfig::S3(S3Config {
                bucket,
                allow_http: endpoint.starts_with("http://"),
                endpoint: Some(endpoint),
                region: Some("us-east-1".into()),
                prefix: Some(format!("export-{}", Uuid::now_v7())),
            });
        }
    }))
    .await;
    common::defer_cleanup(move || async move {
        drop((db, tmp));
    });
    let owner = seed_author(&app, "archive").await;
    let other = seed_author(&app, "other").await;
    if s3 {
        sqlx::query("UPDATE users SET mail='' WHERE id=$1")
            .bind(owner.id)
            .execute(&app.db)
            .await
            .unwrap();
    }
    let bytes = vec![0xBC; 17_000];
    let storage = app.state.files().storage().clone();
    let file = Uuid::now_v7();
    let uri = format!("local://uploads/{file}.jpg");
    let missing = Uuid::now_v7();
    storage.write(&uri, &bytes).await.unwrap();
    let cleanup_storage = storage.clone();
    let cleanup_uri = uri.clone();
    common::defer_cleanup(move || async move {
        if cleanup_storage.exists(&cleanup_uri).await.unwrap() {
            cleanup_storage.delete(&cleanup_uri).await.unwrap();
        }
    });
    for (id, path) in [
        (file, uri.clone()),
        (missing, format!("local://uploads/{missing}.jpg")),
    ] {
        sqlx::query(
            "INSERT INTO
             file_managed(id,owner_id,filename,uri,filemime,filesize,status,created,changed)
             VALUES($1,$2,'photo.jpg',$3,'image/jpeg',$4,1,1,1)",
        )
        .bind(id)
        .bind(owner.id)
        .bind(path)
        .bind(bytes.len() as i64)
        .execute(&app.db)
        .await
        .unwrap();
    }
    assert!(post_request(&app, &owner).await.status().is_redirection());
    let refused = post_request(&app, &owner).await;
    assert_eq!(refused.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(refused.headers().contains_key("retry-after"));
    let id: Uuid =
        sqlx::query_scalar("SELECT id FROM data_export_job WHERE user_id=$1 AND status='queued'")
            .bind(owner.id)
            .fetch_one(&app.db)
            .await
            .unwrap();
    let cleanup_pool = app.db.clone();
    let cleanup_store = storage.clone();
    common::defer_cleanup(move || async move {
        let parts = sqlx::query_scalar::<_, serde_json::Value>(
            "SELECT parts FROM data_export_job WHERE id=$1",
        )
        .bind(id)
        .fetch_optional(&cleanup_pool)
        .await
        .unwrap();
        if let Some(parts) = parts {
            for part in parts.as_array().unwrap() {
                let uri = part["uri"].as_str().unwrap();
                if cleanup_store.exists(uri).await.unwrap() {
                    cleanup_store.delete(uri).await.unwrap();
                }
            }
        }
        sqlx::query("DELETE FROM mail_outbox WHERE dedupe_key=$1")
            .bind(format!("data-export-{id}"))
            .execute(&cleanup_pool)
            .await
            .unwrap();
    });
    let worker = ArchiveWorker {
        pool: app.db.clone(),
        storage: storage.clone(),
        sessions: app.state.session_registry().clone(),
        mail: Some(app.state.email().unwrap().clone()),
        site_url: "http://example.test".into(),
        domains: app.state.tenant_domains().clone(),
        part_max: 8192,
        retention_hours: 168,
        dispatcher: app.state.tap_dispatcher().clone(),
        tap_services: app.state.tap_services().clone(),
        permissions: app.state.permissions().clone(),
    };
    worker.run().await.unwrap();
    let parts: serde_json::Value = sqlx::query_scalar(
        "SELECT parts FROM data_export_job WHERE id=$1 AND status='ready' AND missing=1",
    )
    .bind(id)
    .fetch_one(&app.db)
    .await
    .unwrap();
    let parts = parts.as_array().unwrap();
    assert_eq!(parts.len(), 3);
    let mut joined = Vec::new();
    for (index, part) in parts.iter().enumerate() {
        let uri = part["uri"].as_str().unwrap();
        let path = format!("/user/data-export/{id}/part/{}", index + 1);
        let req = || Request::get(&path).body(Body::empty()).unwrap();
        let response = app.request_with_cookies(req(), &owner.cookies).await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "no-store, private");
        let body = axum::body::to_bytes(response.into_body(), 8192)
            .await
            .unwrap();
        assert_eq!(body.len() as u64, part["size"].as_u64().unwrap());
        joined.extend_from_slice(&body);
        assert_eq!(
            app.request_with_cookies(req(), &other.cookies)
                .await
                .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            app.request(req()).await.headers()["location"],
            "/user/login"
        );
        assert_eq!(
            app.request(
                Request::get(storage.public_url(uri))
                    .body(Body::empty())
                    .unwrap()
            )
            .await
            .status(),
            StatusCode::NOT_FOUND
        );
    }
    let mut archive = zip::ZipArchive::new(Cursor::new(joined)).unwrap();
    let export: serde_json::Value =
        serde_json::from_reader(archive.by_name("export.json").unwrap()).unwrap();
    assert_eq!(export["items"][0]["name"], owner.item_title);
    let manifest: Vec<serde_json::Value> =
        serde_json::from_reader(archive.by_name("manifest.json").unwrap()).unwrap();
    assert_eq!(manifest.len(), 2);
    let photo = manifest
        .iter()
        .find(|f| f["id"] == file.to_string())
        .unwrap();
    let mut entry = archive.by_name(photo["path"].as_str().unwrap()).unwrap();
    assert_eq!(photo["part"], entry.header_start() / 8192 + 1);
    let mut actual = Vec::new();
    entry.read_to_end(&mut actual).unwrap();
    assert_eq!(actual, bytes);
    assert_eq!(photo["sha256"], hex::encode(Sha256::digest(&actual)));
    assert_eq!(
        manifest
            .iter()
            .find(|f| f["id"] == missing.to_string())
            .unwrap()["missing"],
        true
    );
    let key = format!("data-export-{id}");
    let count: i64 = sqlx::query_scalar("SELECT count(*) FROM mail_outbox WHERE dedupe_key=$1")
        .bind(&key)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(count, if s3 { 0 } else { 1 });
    sqlx::query("UPDATE data_export_job SET expires_at=now() WHERE id=$1")
        .bind(id)
        .execute(&app.db)
        .await
        .unwrap();
    worker.run().await.unwrap();
    for p in parts {
        assert!(!storage.exists(p["uri"].as_str().unwrap()).await.unwrap());
    }
    let status: String = sqlx::query_scalar("SELECT status FROM data_export_job WHERE id=$1")
        .bind(id)
        .fetch_one(&app.db)
        .await
        .unwrap();
    assert_eq!(status, "expired");
    storage.delete(&uri).await.unwrap();
    sqlx::query("DELETE FROM file_managed WHERE owner_id=$1")
        .bind(owner.id)
        .execute(&app.db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM mail_outbox WHERE dedupe_key=$1")
        .bind(&key)
        .execute(&app.db)
        .await
        .unwrap();
    cleanup(&app, &owner).await;
    cleanup(&app, &other).await;
    if !s3 {
        failure_and_deletion_cleanup(&app, &worker).await;
    }
    let remaining:i64=sqlx::query_scalar(
            "SELECT (SELECT count(*) FROM users WHERE id IN ($1,$2))+(SELECT count(*) FROM
             data_export_job WHERE id=$3)+(SELECT count(*) FROM file_managed WHERE owner_id=$1)+(SELECT
             count(*) FROM item WHERE author_id IN ($1,$2))+(SELECT count(*) FROM comment WHERE
             author_id IN ($1,$2))+(SELECT count(*) FROM mail_outbox WHERE dedupe_key=$4)",
        )
        .bind(owner.id).bind(other.id).bind(id).bind(key).fetch_one(&app.db).await.unwrap();
    assert_eq!(remaining, 0);
}

#[test]
fn local_archive_preserves_files_and_expires() {
    run_test(Box::pin(archive_round_trip(false)));
}

#[test]
fn s3_archive_preserves_files_for_a_member_without_email() {
    run_test(Box::pin(archive_round_trip(true)));
}

/// Report a storage failure, then clean up a later successful export when
/// the member deletes their account.
async fn failure_and_deletion_cleanup(
    app: &TestApp,
    worker: &trovato_kernel::services::data_export::ArchiveWorker,
) {
    use std::sync::Arc;
    use trovato_kernel::file::LocalFileStorage;
    use trovato_kernel::tap::UserContext;
    let username = format!("expfail_{}", Uuid::now_v7().simple());
    app.create_test_user(
        &username,
        "test-password-123",
        &format!("{username}@example.com"),
    )
    .await;
    let owner = sqlx::query_scalar::<_, Uuid>("SELECT id FROM users WHERE name=$1")
        .bind(username)
        .fetch_one(&app.db)
        .await
        .unwrap();
    let state = app.state.clone();
    common::defer_cleanup(move || async move {
        cleanup_owner(&state, owner).await;
    });
    let broken = tempfile::tempdir().unwrap();
    std::fs::write(broken.path().join("data-export"), "not a directory").unwrap();
    let mut broken_worker = worker.clone();
    broken_worker.storage = Arc::new(LocalFileStorage::new(broken.path(), "/files"));
    for (driver, status) in [(&broken_worker, "failed"), (worker, "ready")] {
        let id = Uuid::now_v7();
        sqlx::query("INSERT INTO data_export_job(id,user_id) VALUES($1,$2)")
            .bind(id)
            .bind(owner)
            .execute(&app.db)
            .await
            .unwrap();
        let key = format!("data-export-{id}");
        let pool = app.db.clone();
        let cleanup_key = key.clone();
        common::defer_cleanup(move || async move {
            sqlx::query("DELETE FROM mail_outbox WHERE dedupe_key=$1")
                .bind(cleanup_key)
                .execute(&pool)
                .await
                .unwrap();
        });
        driver.run().await.unwrap();
        let (actual, error, parts) =
            sqlx::query_as::<_, (String, Option<String>, serde_json::Value)>(
                "SELECT status,error,parts FROM data_export_job WHERE id=$1",
            )
            .bind(id)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(actual, status);
        let text: String =
            sqlx::query_scalar("SELECT text_body FROM mail_outbox WHERE dedupe_key=$1")
                .bind(&key)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert!(text.contains("http://example.test/user/data-export"));
        assert!(!text.contains("/part/"));
        if status == "failed" {
            assert!(error.is_some_and(|e| !e.is_empty()));
            assert!(text.contains("could not be prepared"));
            driver.run().await.unwrap();
        } else {
            assert!(
                app.state
                    .users()
                    .delete(
                        owner,
                        &UserContext::anonymous(),
                        app.state.session_registry()
                    )
                    .await
                    .unwrap()
            );
            assert!(!parts.as_array().unwrap().is_empty());
            for part in parts.as_array().unwrap() {
                assert!(
                    !worker
                        .storage
                        .exists(part["uri"].as_str().unwrap())
                        .await
                        .unwrap()
                );
            }
            let rows: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM data_export_job WHERE user_id=$1")
                    .bind(owner)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            assert_eq!(rows, 0);
        }
    }
}
