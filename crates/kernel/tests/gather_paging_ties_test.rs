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

use common::{defer_cleanup, run_test, shared_app};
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
        let app = shared_app().await;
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
