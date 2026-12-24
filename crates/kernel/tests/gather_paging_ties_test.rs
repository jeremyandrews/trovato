#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Paging an access checked gather whose sort value is shared by many rows.
//!
//! The access pass maps positions from one query (the counting scan) onto
//! others (each page's windows, each page its own request). PostgreSQL only
//! promises an order for rows the `ORDER BY` tells apart, so with ties two
//! queries with different `LIMIT` and `OFFSET` may put tied rows in different
//! orders, and a reader walking the pages could see a row twice and another
//! never. Every page here is read through the real gather service, and every
//! visible row must appear on exactly one page.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use common::{TestApp, defer_cleanup, run_test};
use std::collections::{HashMap, HashSet};
use trovato_kernel::gather::{
    DisplayFormat, FilterOperator, FilterValue, PagerConfig, PagerStyle, QueryContext,
    QueryDefinition, QueryDisplay, QueryFilter, QuerySort, SortDirection,
};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// Rows this test inserts; one in four is unpublished.
const ROWS: i32 = 90;

fn display(per_page: u32) -> QueryDisplay {
    QueryDisplay {
        format: DisplayFormat::Table,
        items_per_page: Some(per_page),
        pager: PagerConfig {
            enabled: true,
            style: PagerStyle::Full,
            show_count: true,
            zero_based: false,
        },
        empty_text: None,
        header: None,
        footer: None,
        canonical_url: None,
        routes: Vec::new(),
        feed: None,
        layout: Default::default(),
    }
}

/// An app where a plugin votes on item access, so a gather's page is read by
/// the access scan: with none it is one count and one page query (B507). The
/// fixture, the only plugin loaded, votes on types of its own.
async fn scanning_app() -> &'static TestApp {
    static APP: tokio::sync::OnceCell<TestApp> = tokio::sync::OnceCell::const_new();
    APP.get_or_init(|| {
        Box::pin(async {
            let dir = common::plugin_copy::copy_with_manifest("test_item_grant", str::to_string);
            let plugins = dir.clone();
            let app = common::boot_with_plugins_enabled(&["test_item_grant"], move |config| {
                config.plugins_dirs = vec![plugins];
            })
            .await;
            std::fs::remove_dir_all(&dir).ok();
            assert!(
                app.state.tap_registry().has_tap("tap_item_access"),
                "build the plugins first: ./scripts/ci-build-plugins.sh"
            );
            app
        })
    })
    .await
}

/// This test's conferences, every one in the same city, sorted by city.
fn definition(marker: &str) -> QueryDefinition {
    QueryDefinition {
        base_table: "item".to_string(),
        item_type: Some("conference".to_string()),
        filters: vec![QueryFilter {
            table_alias: None,
            field: "title".to_string(),
            operator: FilterOperator::Contains,
            value: FilterValue::String(marker.to_string()),
            exposed: false,
            exposed_label: None,
            widget: Default::default(),
        }],
        sorts: vec![QuerySort {
            table_alias: None,
            field: "fields.field_city".to_string(),
            direction: SortDirection::Asc,
            nulls: None,
        }],
        stage_aware: true,
        ..Default::default()
    }
}

/// Read every page from 1 to the pager's last as `viewer`, returning the ids
/// in the order the pages showed them and the totals each page reported.
async fn walk(
    app: &common::TestApp,
    marker: &str,
    viewer: UserContext,
    per_page: u32,
) -> (Vec<String>, Vec<u64>) {
    let ctx = QueryContext {
        current_user_id: viewer.authenticated.then_some(viewer.id),
        viewer: Some(viewer),
        ..Default::default()
    };
    let definition = definition(marker);
    let mut seen = Vec::new();
    let mut totals = Vec::new();
    let mut page = 1;
    loop {
        let result = app
            .state
            .gather()
            .execute_definition(
                &definition,
                &display(per_page),
                page,
                HashMap::new(),
                LIVE_STAGE_ID,
                &ctx,
            )
            .await
            .expect("gather executes");
        assert!(!result.access_capped, "page {page} capped");
        seen.extend(
            result
                .items
                .iter()
                .filter_map(|v| v.get("id").and_then(|i| i.as_str()).map(String::from)),
        );
        totals.push(result.total);
        if !result.has_next || page > ROWS as u32 {
            break;
        }
        page += 1;
    }
    (seen, totals)
}

#[test]
fn tied_rows_appear_on_exactly_one_page() {
    run_test(async {
        let app = scanning_app().await;
        app.ensure_conference_type().await;

        let marker = format!("PAGETIE-{}", Uuid::now_v7().simple());
        {
            let pool = app.db.clone();
            let marker = marker.clone();
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE title LIKE $1 || '%'")
                    .bind(&marker)
                    .execute(&pool)
                    .await;
            });
        }
        // One city for all, one created time for all: nothing but the
        // database's whim tells the rows apart.
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, stage_id, fields) \
             SELECT gen_random_uuid(), 'conference', $1 || ' ' || gs::text, \
                    '00000000-0000-0000-0000-000000000000', \
                    CASE WHEN gs % 4 = 0 THEN 0 ELSE 1 END, 1000, 1000, $2, \
                    '{\"field_city\": {\"value\": \"Barga\"}}'::jsonb \
             FROM generate_series(1, $3) AS gs",
        )
        .bind(&marker)
        .bind(LIVE_STAGE_ID)
        .bind(ROWS)
        .execute(&app.db)
        .await
        .expect("insert tied conferences");

        let published: HashSet<String> = sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM item WHERE title LIKE $1 || '%' AND status = 1",
        )
        .bind(&marker)
        .fetch_all(&app.db)
        .await
        .expect("published ids")
        .into_iter()
        .map(|id| id.to_string())
        .collect();
        assert!(published.len() >= 60, "fixture has {}", published.len());

        let mut anonymous = UserContext::anonymous();
        anonymous.permissions = vec!["access content".to_string()];
        // Signed in, but no right to unpublished items by another author: the
        // drafts reach the access pass as candidates and are denied there.
        let member = UserContext::authenticated(Uuid::now_v7(), vec!["access content".to_string()]);

        for (who, viewer) in [("anonymous", anonymous), ("member", member)] {
            for per_page in [7, 10, 1] {
                let (seen, totals) = walk(app, &marker, viewer.clone(), per_page).await;
                let distinct: HashSet<&String> = seen.iter().collect();
                assert_eq!(
                    distinct.len(),
                    seen.len(),
                    "{who}, {per_page} a page: a row appeared on two pages"
                );
                let seen_set: HashSet<String> = seen.iter().cloned().collect();
                assert_eq!(
                    seen_set, published,
                    "{who}, {per_page} a page: pages skipped or invented rows"
                );
                assert!(
                    totals.iter().all(|t| *t == published.len() as u64),
                    "{who}, {per_page} a page: totals {totals:?}"
                );
            }
        }
    });
}

/// A page placed by the counting scan and read by its windows sees one list,
/// even while other rows commit between those statements: drafts
/// the viewer cannot see keep landing ahead of the visible rows, and every page read
/// meanwhile still holds every visible row.
#[test]
fn a_page_read_while_rows_commit_keeps_its_rows() {
    run_test(async {
        let app = scanning_app().await;
        app.ensure_conference_type().await;

        let marker = format!("PAGESNAP-{}", Uuid::now_v7().simple());
        {
            let pool = app.db.clone();
            let marker = marker.clone();
            defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM item WHERE title LIKE $1 || '%'")
                    .bind(&marker)
                    .execute(&pool)
                    .await;
            });
        }
        // Five visible rows, drafts between them (so the access pass between
        // the scan and the windows takes a while), the oldest visible last.
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, stage_id, fields) \
             SELECT gen_random_uuid(), 'conference', $1 || ' ' || gs::text, \
                    '00000000-0000-0000-0000-000000000000', \
                    CASE WHEN gs % 40 = 1 THEN 1 ELSE 0 END, 1000 + gs, 1000 + gs, $2, \
                    '{\"field_city\": {\"value\": \"Barga\"}}'::jsonb \
             FROM generate_series(1, 200) AS gs",
        )
        .bind(&marker)
        .bind(LIVE_STAGE_ID)
        .execute(&app.db)
        .await
        .expect("insert conferences");
        let published: Vec<String> = sqlx::query_scalar::<_, Uuid>(
            "SELECT id FROM item WHERE title LIKE $1 || '%' AND status = 1 ORDER BY created DESC",
        )
        .bind(&marker)
        .fetch_all(&app.db)
        .await
        .expect("published ids")
        .into_iter()
        .map(|id| id.to_string())
        .collect();
        assert_eq!(published.len(), 5);

        // Newer drafts, committed one at a time while the pages are read.
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let writer = {
            let pool = app.db.clone();
            let marker = marker.clone();
            let stop = stop.clone();
            tokio::spawn(async move {
                let mut n = 0i64;
                // 60, a few milliseconds apart: the list stays inside one
                // scan, so no page is capped.
                while n < 60 && !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    n += 1;
                    sqlx::query(
                        "INSERT INTO item (id, type, title, author_id, status, created, changed, stage_id, fields) \
                         VALUES (gen_random_uuid(), 'conference', $1 || ' new ' || $2::text, \
                                 '00000000-0000-0000-0000-000000000000', 0, 5000 + $2, 5000 + $2, $3, '{}'::jsonb)",
                    )
                    .bind(&marker)
                    .bind(n)
                    .bind(LIVE_STAGE_ID)
                    .execute(&pool)
                    .await
                    .expect("insert a newer draft");
                    tokio::time::sleep(std::time::Duration::from_millis(3)).await;
                }
                n
            })
        };

        // Signed in without the right to others' drafts: the drafts are
        // candidates the access pass denies, not rows SQL leaves out.
        let member = UserContext::authenticated(Uuid::now_v7(), vec!["access content".to_string()]);
        let ctx = QueryContext {
            current_user_id: Some(member.id),
            viewer: Some(member),
            ..Default::default()
        };
        let mut definition = definition(&marker);
        definition.sorts = vec![QuerySort {
            table_alias: None,
            field: "created".to_string(),
            direction: SortDirection::Desc,
            nulls: None,
        }];
        let mut short = Vec::new();
        // Read until the writer is done.
        for read in 0..100 {
            if writer.is_finished() {
                break;
            }
            let result = app
                .state
                .gather()
                .execute_definition(
                    &definition,
                    &display(20),
                    1,
                    HashMap::new(),
                    LIVE_STAGE_ID,
                    &ctx,
                )
                .await
                .expect("gather executes");
            assert!(!result.access_capped, "read {read} capped");
            let ids: Vec<String> = result
                .items
                .iter()
                .filter_map(|v| v.get("id").and_then(|i| i.as_str()).map(String::from))
                .collect();
            if ids != published {
                short.push((read, ids.len(), result.total));
            }
        }
        stop.store(true, std::sync::atomic::Ordering::Relaxed);
        let inserted = writer.await.expect("writer");
        assert!(inserted > 0, "the writer ran");
        assert!(
            short.is_empty(),
            "pages missed visible rows (read, rows, total), {inserted} drafts committed meanwhile: {short:?}"
        );
    });
}
