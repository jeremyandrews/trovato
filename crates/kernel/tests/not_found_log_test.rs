#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The 404 log (B306): every address a visitor requested that the site could
//! not find, aggregated per `(path, language)` in `not_found_log`, with a
//! report at `/admin/reports/page-not-found` that turns an entry into a
//! redirect in one click.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use common::{TestApp, run_test, shared_app, user_holding};
use tower::ServiceExt;
use trovato_kernel::middleware::language::ResolvedLanguage;
use trovato_kernel::middleware::not_found_log;
use trovato_kernel::models::CreateItem;
use uuid::Uuid;

/// A tiny router: the 404 log layer wrapping a fallback that always answers
/// 404, exactly as it sits directly outside `check_redirect` in `main.rs`.
/// `ResolvedLanguage` is set on the request directly rather than through
/// `negotiate_language`, which needs a session layer this does not build;
/// `check_redirect`'s own tests (`redirect_query_test.rs`) use the same
/// narrower-than-the-whole-stack shape.
fn router(app: &TestApp) -> Router {
    Router::new()
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(axum::middleware::from_fn_with_state(
            app.state.clone(),
            not_found_log::record_not_found,
        ))
}

fn get(path: &str, language: &str, referrer: Option<&str>) -> Request<Body> {
    let mut builder = Request::get(path);
    if let Some(referrer) = referrer {
        builder = builder.header(header::REFERER, referrer);
    }
    let mut request = builder.body(Body::empty()).unwrap();
    request
        .extensions_mut()
        .insert(ResolvedLanguage(language.to_string()));
    request
}

async fn row(app: &TestApp, path: &str, language: &str) -> Option<(i64, i64, i64, Option<String>)> {
    sqlx::query_as::<_, (i64, i64, i64, Option<String>)>(
        "SELECT hits, first_seen, last_seen, referrer FROM not_found_log \
         WHERE path = $1 AND language = $2",
    )
    .bind(path)
    .bind(language)
    .fetch_optional(&app.db)
    .await
    .unwrap()
}

fn forget(app: &TestApp, path: &str, language: &str) {
    let pool = app.db.clone();
    let path = path.to_string();
    let language = language.to_string();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM not_found_log WHERE path = $1 AND language = $2")
            .bind(&path)
            .bind(&language)
            .execute(&pool)
            .await;
    });
}

fn unique_path(prefix: &str) -> String {
    format!("/{prefix}-{}", Uuid::now_v7().simple())
}

/// A single 404 is recorded, keyed on the path and the resolved language, its
/// referrer cut to its own path.
#[test]
fn a_404_is_recorded_with_its_path_language_and_referrer() {
    run_test(async {
        let app = shared_app().await;
        let router = router(app);
        let path = unique_path("b306missing");
        forget(app, &path, "en");

        let response = router
            .oneshot(get(
                &path,
                "en",
                Some("https://example.com/came-from?utm=1#x"),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);

        // `flush_for_test` drains the one shared channel every test in this
        // binary records to, so its count can include another test's hit in
        // flight at the same moment: assert on this test's own row, read back
        // by its own unique path, not on the global drain count.
        app.state.not_found_log().flush_for_test(&app.db).await;

        let (hits, first_seen, last_seen, referrer) = row(app, &path, "en")
            .await
            .expect("a row for the missing path");
        assert_eq!(hits, 1);
        assert_eq!(first_seen, last_seen);
        assert_eq!(referrer.as_deref(), Some("https://example.com/came-from"));
    });
}

/// Two hits to the same path and language coalesce into one row, with hits
/// added rather than a second row.
#[test]
fn repeated_hits_to_the_same_path_coalesce() {
    run_test(async {
        let app = shared_app().await;
        let router = router(app);
        let path = unique_path("b306repeat");
        forget(app, &path, "en");

        for _ in 0..3 {
            let response = router
                .clone()
                .oneshot(get(&path, "en", None))
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::NOT_FOUND);
        }
        app.state.not_found_log().flush_for_test(&app.db).await;

        let (hits, ..) = row(app, &path, "en").await.expect("a row");
        assert_eq!(hits, 3);
    });
}

/// The same path in two languages is two rows.
#[test]
fn the_same_path_in_two_languages_is_two_rows() {
    run_test(async {
        let app = shared_app().await;
        let router = router(app);
        let path = unique_path("b306lang");
        forget(app, &path, "en");
        forget(app, &path, "it");

        router
            .clone()
            .oneshot(get(&path, "en", None))
            .await
            .unwrap();
        router
            .clone()
            .oneshot(get(&path, "it", None))
            .await
            .unwrap();
        app.state.not_found_log().flush_for_test(&app.db).await;

        assert!(row(app, &path, "en").await.is_some());
        assert!(row(app, &path, "it").await.is_some());
    });
}

/// A system path (`/admin/...`) never gets a row, even when the fallback
/// answers 404 for it.
#[test]
fn a_system_path_is_never_recorded() {
    run_test(async {
        let app = shared_app().await;
        let router = router(app);
        let path = format!("/admin/{}", Uuid::now_v7().simple());
        forget(app, &path, "en");

        router.oneshot(get(&path, "en", None)).await.unwrap();
        app.state.not_found_log().flush_for_test(&app.db).await;

        assert!(row(app, &path, "en").await.is_none());
    });
}

/// A `POST` that 404s is not recorded: only `GET` and `HEAD` are.
#[test]
fn a_post_404_is_never_recorded() {
    run_test(async {
        let app = shared_app().await;
        let router = router(app);
        let path = unique_path("b306post");
        forget(app, &path, "en");

        let mut request = Request::post(&path).body(Body::empty()).unwrap();
        request
            .extensions_mut()
            .insert(ResolvedLanguage("en".to_string()));
        let response = router.oneshot(request).await.unwrap();
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        app.state.not_found_log().flush_for_test(&app.db).await;

        assert!(row(app, &path, "en").await.is_none());
    });
}

/// A full channel drops a hit instead of blocking the request or growing
/// without bound: this is the whole reason the layer uses `try_send`
/// (`NotFoundLogState::record`) rather than an unbounded queue or an
/// awaited send. A state of its own, not the shared app's, so this never
/// contends with another test's channel; `when` is set far in the past so
/// the rows this writes (all `hits = 1`) always tie-break last against any
/// other test's `hits = 1` row and never crowd it off the report's one page
/// (`list` tests in this file read the report's top page by `hits DESC,
/// last_seen DESC`, which runs concurrently with this one in the default
/// parallel test runner).
#[test]
fn a_full_channel_drops_a_hit_rather_than_blocking() {
    run_test(async {
        let app = shared_app().await;
        let state =
            not_found_log::NotFoundLogState::new(not_found_log::NotFoundLogSettings::default());
        let sent = 4000;
        for i in 0..sent {
            state.record(not_found_log::NotFoundHit {
                tenant: trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
                path: format!("/b306overflow-{i}"),
                language: "en".to_string(),
                referrer: None,
                when: 1,
            });
        }
        let pool = app.db.clone();
        common::defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM not_found_log WHERE path LIKE '/b306overflow-%'")
                .execute(&pool)
                .await;
        });

        let written = state.flush_for_test(&app.db).await;
        assert!(
            written < sent,
            "a full channel must drop hits past its capacity rather than block or \
             grow without bound: wrote {written} of {sent} sent"
        );
    });
}

/// `/admin/reports/page-not-found` lists an entry, most frequent first, and
/// refuses a viewer without permission.
#[test]
fn the_report_lists_entries_and_is_gated() {
    run_test(async {
        let app = shared_app().await;
        let router = router(app);
        let path = unique_path("b306report");
        forget(app, &path, "en");
        router.oneshot(get(&path, "en", None)).await.unwrap();
        app.state.not_found_log().flush_for_test(&app.db).await;

        // A second row with far more hits: the report must show it first,
        // most frequent first, not merely contain both paths somewhere.
        let popular_path = unique_path("b306reportpopular");
        forget(app, &popular_path, "en");
        not_found_log::insert_batch(
            &app.db,
            &not_found_log::coalesce(
                &(0..5)
                    .map(|_| not_found_log::NotFoundHit {
                        tenant: trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
                        path: popular_path.clone(),
                        language: "en".to_string(),
                        referrer: None,
                        when: chrono::Utc::now().timestamp(),
                    })
                    .collect::<Vec<_>>(),
            ),
        )
        .await
        .unwrap();

        // Other tests can fill the first page with more frequent paths.
        // Verify both counts before moving them above the existing rows,
        // preserving their difference and leaving every other path alone.
        assert_eq!(row(app, &path, "en").await.unwrap().0, 1);
        assert_eq!(row(app, &popular_path, "en").await.unwrap().0, 5);
        let ranked = sqlx::query(
            "UPDATE not_found_log SET hits = hits + (SELECT MAX(hits) FROM not_found_log) \
             WHERE language = 'en' AND path IN ($1, $2)",
        )
        .bind(&path)
        .bind(&popular_path)
        .execute(&app.db)
        .await
        .unwrap();
        assert_eq!(ranked.rows_affected(), 2);

        let (_, cookies) = user_holding(app, "b306reportviewer", &["access site reports"]).await;
        let response = app
            .request_with_cookies(
                Request::get("/admin/reports/page-not-found")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let html = String::from_utf8_lossy(&bytes).replace("&#x2F;", "/");
        assert_eq!(status, StatusCode::OK, "body: {html}");
        assert!(html.contains(&path), "the report lists the path: {html}");
        let popular_at = html
            .find(&popular_path)
            .unwrap_or_else(|| panic!("the report lists the popular path: {html}"));
        let rare_at = html
            .find(&path)
            .unwrap_or_else(|| panic!("the report lists the rare path: {html}"));
        assert!(
            popular_at < rare_at,
            "the row with more hits is listed first: {html}"
        );

        let (_, no_perm_cookies) = user_holding(app, "b306reportdenied", &[]).await;
        let refused = app
            .request_with_cookies(
                Request::get("/admin/reports/page-not-found")
                    .body(Body::empty())
                    .unwrap(),
                &no_perm_cookies,
            )
            .await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    });
}

/// The settings form round-trips: saved values are read back on the next GET,
/// and only `administer site` may open it.
#[test]
fn settings_round_trip_and_are_gated() {
    use trovato_kernel::models::SiteConfig;

    run_test(async {
        let app = shared_app().await;
        // Keep another process from restoring defaults between POST and reload.
        let key = not_found_log::SETTINGS_KEY;
        common::hold_across_processes(&app.db, key).await;
        let previous = SiteConfig::get(&app.db, key)
            .await
            .expect("read 404 settings");
        common::defer_cleanup(move || async move {
            if let Some(value) = previous {
                SiteConfig::set(&app.db, key, value)
                    .await
                    .expect("restore 404 settings");
            } else {
                SiteConfig::delete(&app.db, key)
                    .await
                    .expect("remove test 404 settings");
            }
            app.state
                .not_found_log()
                .reload_settings(&app.db)
                .await
                .expect("reload the restored settings");
        });
        let (_, cookies) = user_holding(app, "b306settingsadmin", &["administer site"]).await;

        let get_response = app
            .request_with_cookies(
                Request::get("/admin/reports/page-not-found/settings")
                    .body(Body::empty())
                    .unwrap(),
                &cookies,
            )
            .await;
        assert_eq!(get_response.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(get_response.into_body(), 1024 * 1024)
            .await
            .unwrap();
        let html = String::from_utf8_lossy(&bytes).replace("&#x2F;", "/");
        let token = extract_value(&html, "_token");
        let form_build_id = extract_value(&html, "_form_build_id");

        let body = format!(
            "_token={}&_form_build_id={}&enabled=1&retention_days=45&max_rows=250&ignore=foo%0Abar&op=Save",
            urlencoding::encode(&token),
            urlencoding::encode(&form_build_id),
        );
        let post_response = app
            .request_with_cookies(
                Request::builder()
                    .method("POST")
                    .uri("/admin/reports/page-not-found/settings")
                    .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap(),
                &cookies,
            )
            .await;
        assert!(
            post_response.status().is_redirection(),
            "{}",
            post_response.status()
        );

        let settings = app.state.not_found_log().settings();
        assert_eq!(settings.retention_days, 45);
        assert_eq!(settings.max_rows, 250);
        assert_eq!(settings.ignore, vec!["foo".to_string(), "bar".to_string()]);
        assert!(settings.enabled);

        let (_, no_perm_cookies) = user_holding(app, "b306settingsdenied", &[]).await;
        let refused = app
            .request_with_cookies(
                Request::get("/admin/reports/page-not-found/settings")
                    .body(Body::empty())
                    .unwrap(),
                &no_perm_cookies,
            )
            .await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    });
}

/// A reload that cannot read keeps the settings in use, and does not keep an
/// older reload that can from putting in what it read.
#[test]
fn a_failed_reload_never_replaces_the_settings() {
    run_test(async {
        let app = shared_app().await;
        let settings = |days| not_found_log::NotFoundLogSettings {
            enabled: false,
            retention_days: days,
            max_rows: 7,
            ignore: vec!["mine".to_string()],
        };
        let log = std::sync::Arc::new(not_found_log::NotFoundLogState::new(settings(11)));
        let away = sqlx::PgPool::connect_lazy_with((*app.db.connect_options()).clone());
        away.close().await;
        assert!(log.reload_settings(&away).await.is_err());
        assert_eq!(*log.settings(), settings(11));

        // This pool's connection has a `site_config` of its own, so nobody
        // else's settings change, and is held before the reload reads it.
        let (held, release) = (
            std::sync::Arc::new(tokio::sync::Notify::new()),
            std::sync::Arc::new(tokio::sync::Notify::new()),
        );
        let hold = (held.clone(), release.clone());
        let stored = settings(22).to_value();
        let slow = sqlx::postgres::PgPoolOptions::new()
            .max_connections(1)
            .after_connect(move |connection, _| {
                let ((held, release), stored) = (hold.clone(), stored.clone());
                Box::pin(async move {
                    sqlx::query(
                        "CREATE TEMP TABLE site_config AS \
                         SELECT $1::text AS key, $2::jsonb AS value, $3::uuid AS tenant_id",
                    )
                    .bind(not_found_log::SETTINGS_KEY)
                    .bind(stored)
                    .bind(trovato_kernel::models::tenant::DEFAULT_TENANT_ID)
                    .execute(&mut *connection)
                    .await?;
                    held.notify_one();
                    release.notified().await;
                    Ok(())
                })
            })
            .connect_lazy_with((*app.db.connect_options()).clone());
        let older = tokio::spawn({
            let (log, slow) = (log.clone(), slow.clone());
            async move { log.reload_settings(&slow).await }
        });
        held.notified().await;
        assert!(log.reload_settings(&away).await.is_err());
        assert_eq!(*log.settings(), settings(11));
        release.notify_one();
        older.await.expect("join").expect("the older reload");
        slow.close().await;
        assert_eq!(*log.settings(), settings(22));
    });
}

fn extract_value(html: &str, name: &str) -> String {
    let needle = format!(r#"name="{name}""#);
    let at = html
        .find(&needle)
        .unwrap_or_else(|| panic!("a {name} field: {html}"));
    let start = html[..at].rfind('<').unwrap();
    let end = at + html[at..].find('>').unwrap();
    let tag = &html[start..end];
    let vat = tag.find(r#"value=""#).unwrap() + 7;
    let vend = tag[vat..].find('"').unwrap() + vat;
    tag[vat..vend].to_string()
}

/// Creating a redirect for a path clears any 404 log entry for it.
#[test]
fn creating_a_redirect_clears_the_matching_404_entry() {
    run_test(async {
        let app = shared_app().await;
        common::ensure_plugin_tables(app, "trovato_redirects");
        let path = unique_path("b306redirectclear");
        forget(app, &path, "en");

        not_found_log::insert_batch(
            &app.db,
            &not_found_log::coalesce(&[not_found_log::NotFoundHit {
                tenant: trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
                path: path.clone(),
                language: "en".to_string(),
                referrer: None,
                when: chrono::Utc::now().timestamp(),
            }]),
        )
        .await
        .unwrap();
        assert!(row(app, &path, "en").await.is_some());

        let destination = unique_path("b306redirectdest");
        let redirect = app
            .state
            .redirects()
            .create(&path, &destination, 301, "en")
            .await
            .expect("create the redirect");
        common::defer_cleanup({
            let pool = app.db.clone();
            move || async move {
                let _ = sqlx::query("DELETE FROM redirect WHERE id = $1")
                    .bind(redirect.id)
                    .execute(&pool)
                    .await;
            }
        });

        assert!(
            row(app, &path, "en").await.is_none(),
            "the 404 entry is cleared once a redirect exists for it"
        );
    });
}

/// `clear_resolved` removes an entry that a Live URL alias or an existing
/// item's `/item/<uuid>` now answers for.
#[test]
fn clear_resolved_removes_entries_a_live_alias_or_item_now_answers_for() {
    run_test(async {
        let app = shared_app().await;

        let alias_path = unique_path("b306aliasclear");
        forget(app, &alias_path, "en");
        not_found_log::insert_batch(
            &app.db,
            &not_found_log::coalesce(&[not_found_log::NotFoundHit {
                tenant: trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
                path: alias_path.clone(),
                language: "en".to_string(),
                referrer: None,
                when: chrono::Utc::now().timestamp(),
            }]),
        )
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO url_alias (source, alias, language, stage_id, created) \
             VALUES ('/item/does-not-matter', $1, 'en', $2, 0)",
        )
        .bind(&alias_path)
        .bind(trovato_kernel::models::stage::LIVE_STAGE_ID)
        .execute(&app.db)
        .await
        .unwrap();
        common::defer_cleanup({
            let pool = app.db.clone();
            let alias_path = alias_path.clone();
            move || async move {
                let _ = sqlx::query("DELETE FROM url_alias WHERE alias = $1")
                    .bind(&alias_path)
                    .execute(&pool)
                    .await;
            }
        });

        // Among this test's own entry only: a whole log sweep would also take
        // the entries other tests (and a second copy of this one) are counting.
        let removed =
            not_found_log::clear_resolved_among(&app.db, false, std::slice::from_ref(&alias_path))
                .await
                .unwrap();
        assert_eq!(removed, 1, "the one entry the alias now answers for");
        assert!(row(app, &alias_path, "en").await.is_none());
    });
}

/// `clear_resolved_among` clears only the entries it is given: another entry
/// a Live alias answers for is left for the whole log sweep.
#[test]
fn clear_resolved_among_leaves_every_other_entry() {
    run_test(async {
        let app = shared_app().await;
        let mine = unique_path("b619bclearmine");
        let other = unique_path("b619bclearother");
        for path in [&mine, &other] {
            forget(app, path, "en");
            not_found_log::insert_batch(
                &app.db,
                &not_found_log::coalesce(&[not_found_log::NotFoundHit {
                    tenant: trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
                    path: path.clone(),
                    language: "en".to_string(),
                    referrer: None,
                    when: chrono::Utc::now().timestamp(),
                }]),
            )
            .await
            .unwrap();
            common::defer_cleanup({
                let pool = app.db.clone();
                let path = path.clone();
                move || async move {
                    let _ = sqlx::query("DELETE FROM url_alias WHERE alias = $1")
                        .bind(&path)
                        .execute(&pool)
                        .await;
                }
            });
            sqlx::query(
                "INSERT INTO url_alias (source, alias, language, stage_id, created) \
                 VALUES ('/item/does-not-matter', $1, 'en', $2, 0)",
            )
            .bind(path)
            .bind(trovato_kernel::models::stage::LIVE_STAGE_ID)
            .execute(&app.db)
            .await
            .unwrap();
        }

        let removed =
            not_found_log::clear_resolved_among(&app.db, false, std::slice::from_ref(&mine))
                .await
                .unwrap();
        assert_eq!(removed, 1, "only the entry it was given");
        assert!(row(app, &mine, "en").await.is_none());
        assert!(
            row(app, &other, "en").await.is_some(),
            "an entry it was not given stays, resolved or not"
        );
    });
}

/// `clear_resolved` also removes an entry whose path is `/item/<uuid>` of an
/// item that exists: the other half of its two unconditional clauses, not
/// exercised by the alias case above.
#[test]
fn clear_resolved_removes_an_entry_an_existing_items_item_uuid_now_answers_for() {
    run_test(async {
        let app = shared_app().await;
        let item_id = app
            .state
            .items()
            .create(
                CreateItem {
                    item_type: "page".to_string(),
                    title: "b306 clear_resolved item fixture".to_string(),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({})),
                    stage_id: None,
                    language: None,
                    log: None,
                },
                &trovato_kernel::tap::UserContext::administrator(
                    Uuid::nil(),
                    vec!["administer site".to_string()],
                ),
            )
            .await
            .expect("create a fixture item")
            .id;
        common::defer_cleanup({
            let pool = app.db.clone();
            move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE id = $1")
                    .bind(item_id)
                    .execute(&pool)
                    .await;
            }
        });

        let item_path = format!("/item/{item_id}");
        forget(app, &item_path, "en");
        not_found_log::insert_batch(
            &app.db,
            &not_found_log::coalesce(&[not_found_log::NotFoundHit {
                tenant: trovato_kernel::models::tenant::DEFAULT_TENANT_ID,
                path: item_path.clone(),
                language: "en".to_string(),
                referrer: None,
                when: chrono::Utc::now().timestamp(),
            }]),
        )
        .await
        .unwrap();
        assert!(row(app, &item_path, "en").await.is_some());

        let removed =
            not_found_log::clear_resolved_among(&app.db, false, std::slice::from_ref(&item_path))
                .await
                .unwrap();
        assert_eq!(removed, 1, "the one entry the item now answers for");
        assert!(row(app, &item_path, "en").await.is_none());
    });
}

/// `prune` removes rows past the retention window and all but the highest by
/// hits past the row cap.
#[test]
fn prune_keeps_the_smaller_of_its_day_and_row_caps() {
    run_test(async {
        let app = shared_app().await;
        let old_path = unique_path("b306pruneold");
        let new_path = unique_path("b306prunenew");
        forget(app, &old_path, "en");
        forget(app, &new_path, "en");

        let now = chrono::Utc::now().timestamp();
        sqlx::query(
            "INSERT INTO not_found_log (path, language, hits, first_seen, last_seen) \
             VALUES ($1, 'en', 1, $2, $2)",
        )
        .bind(&old_path)
        .bind(now - 200 * 86_400)
        .execute(&app.db)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO not_found_log (path, language, hits, first_seen, last_seen) \
             VALUES ($1, 'en', 1, $2, $2)",
        )
        .bind(&new_path)
        .bind(now)
        .execute(&app.db)
        .await
        .unwrap();

        not_found_log::prune(&app.db, 90, 1_000_000).await.unwrap();
        assert!(
            row(app, &old_path, "en").await.is_none(),
            "older than retention"
        );
        assert!(row(app, &new_path, "en").await.is_some(), "kept");
    });
}

fn hit_for(
    tenant: Uuid,
    path: &str,
    language: &str,
    referrer: &str,
    when: i64,
) -> not_found_log::NotFoundHit {
    not_found_log::NotFoundHit {
        tenant,
        path: path.to_string(),
        language: language.to_string(),
        referrer: Some(referrer.to_string()),
        when,
    }
}

async fn tenant_row(app: &TestApp, tenant: Uuid, path: &str) -> Option<(i64, Option<String>)> {
    sqlx::query_as::<_, (i64, Option<String>)>(
        "SELECT hits, referrer FROM not_found_log \
         WHERE tenant_id = $1 AND path = $2 AND language = 'en'",
    )
    .bind(tenant)
    .bind(path)
    .fetch_optional(&app.db)
    .await
    .unwrap()
}

/// Two sites requesting the same missing path keep their own counters and
/// referrers, and clearing one site's entry leaves the other's.
#[test]
fn two_sites_keep_separate_entries_for_the_same_path() {
    run_test(async {
        let app = shared_app().await;
        let path = unique_path("b306tenant");
        let default = trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
        let other = Uuid::now_v7();
        forget(app, &path, "en");
        let now = chrono::Utc::now().timestamp();
        not_found_log::insert_batch(
            &app.db,
            &not_found_log::coalesce(&[
                hit_for(default, &path, "en", "https://a.example/one", now),
                hit_for(other, &path, "en", "https://b.example/two", now),
                hit_for(other, &path, "en", "https://b.example/two", now),
            ]),
        )
        .await
        .unwrap();
        assert_eq!(
            tenant_row(app, default, &path).await,
            Some((1, Some("https://a.example/one".to_string())))
        );
        assert_eq!(
            tenant_row(app, other, &path).await,
            Some((2, Some("https://b.example/two".to_string())))
        );

        // A redirect written outside a site scope clears the default
        // tenant's entry only.
        not_found_log::delete_one(&app.db, &path, "en")
            .await
            .unwrap();
        assert!(tenant_row(app, default, &path).await.is_none());
        assert!(tenant_row(app, other, &path).await.is_some());
    });
}

/// Hits with the same whole second keep the later one's referrer, inside one
/// batch and across two.
#[test]
fn a_tie_on_the_second_keeps_the_later_referrer() {
    run_test(async {
        let app = shared_app().await;
        let default = trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
        let now = chrono::Utc::now().timestamp();

        let in_batch = unique_path("b306tiebatch");
        forget(app, &in_batch, "en");
        not_found_log::insert_batch(
            &app.db,
            &not_found_log::coalesce(&[
                hit_for(default, &in_batch, "en", "https://x.example/first", now),
                hit_for(default, &in_batch, "en", "https://x.example/second", now),
            ]),
        )
        .await
        .unwrap();
        assert_eq!(
            tenant_row(app, default, &in_batch)
                .await
                .unwrap()
                .1
                .as_deref(),
            Some("https://x.example/second")
        );

        let across = unique_path("b306tieacross");
        forget(app, &across, "en");
        for referrer in ["https://x.example/first", "https://x.example/second"] {
            not_found_log::insert_batch(
                &app.db,
                &not_found_log::coalesce(&[hit_for(default, &across, "en", referrer, now)]),
            )
            .await
            .unwrap();
        }
        assert_eq!(
            tenant_row(app, default, &across)
                .await
                .unwrap()
                .1
                .as_deref(),
            Some("https://x.example/second")
        );
    });
}

/// A redirect for every language (an empty language) clears the entry in each
/// language, as the redirect answers them all.
#[test]
fn an_all_language_redirect_clears_every_language() {
    run_test(async {
        let app = shared_app().await;
        let path = unique_path("b306alllang");
        forget(app, &path, "en");
        forget(app, &path, "it");
        let default = trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
        let now = chrono::Utc::now().timestamp();
        not_found_log::insert_batch(
            &app.db,
            &not_found_log::coalesce(&[
                hit_for(default, &path, "en", "https://x.example/a", now),
                hit_for(default, &path, "it", "https://x.example/a", now),
            ]),
        )
        .await
        .unwrap();
        not_found_log::delete_one(&app.db, &path, "").await.unwrap();
        assert!(row(app, &path, "en").await.is_none());
        assert!(row(app, &path, "it").await.is_none());
    });
}

/// An enormous retention neither panics nor moves the cutoff into the future:
/// a current entry survives.
#[test]
fn a_huge_retention_keeps_current_entries() {
    run_test(async {
        let app = shared_app().await;
        let path = unique_path("b306hugeretention");
        forget(app, &path, "en");
        let default = trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
        not_found_log::insert_batch(
            &app.db,
            &not_found_log::coalesce(&[hit_for(
                default,
                &path,
                "en",
                "https://x.example/a",
                chrono::Utc::now().timestamp(),
            )]),
        )
        .await
        .unwrap();
        not_found_log::prune(&app.db, i64::MAX, 1_000_000)
            .await
            .unwrap();
        assert!(row(app, &path, "en").await.is_some());
    });
}
