#![allow(clippy::unwrap_used, clippy::expect_used)]
//! An item gather's page on a site where no plugin votes on item access
//! (B507): one count and one page query, the rows and the total being exactly
//! filter then paginate over `ItemService::check_access`; and the access scan a
//! signed in reader keeps where one does. The anonymous visitor there is
//! `gather_counted_votes_test`'s.
//!
//! The agreement test was written before the counted page and passes on the
//! access scan too: the two paths answer alike, which is what lets the scan
//! be skipped. Its site is generated from [`SEED`], so a failure reproduces.
//!
//! Requires Postgres and Redis; runs in CI.

mod common;
#[path = "gather_counted_seed/mod.rs"]
mod seed;

use common::{defer_cleanup, run_test};
use seed::*;
use serde_json::json;
use std::collections::HashMap;
use trovato_kernel::gather::QueryDefinition;
use trovato_kernel::models::Item;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// The first page, the last, the one past it and one between, of 300 random
/// gathers as random viewers, hold the rows and report the total that filtering
/// the whole listing with `check_access` and then cutting pages gives.
#[test]
fn a_page_without_an_access_plugin_is_filter_then_paginate() {
    run_test(async {
        Box::pin(pages_agree(plain_app(), Extra::Nothing)).await;
    });
}

#[test]
fn a_listing_past_the_scan_cap_pages_to_its_end() {
    run_test(async {
        pages_to_its_end(plain_app(), 20, 179).await;
    });
}

#[test]
fn a_counted_page_is_one_count_and_one_page_query() {
    run_test(async {
        one_count_and_one_page_query(plain_app()).await;
    });
}

/// A page size of nothing shows one row a page, on this path as on the scan.
#[test]
fn a_page_size_of_zero_shows_one_row() {
    run_test(async {
        // The scan is a signed in reader's: a visitor's page is counted.
        let member = UserContext::authenticated(Uuid::now_v7(), vec!["access content".to_string()]);
        for (app, viewer) in [
            (plain_app(), anonymous(&["access content"])),
            (deciding_app(), member),
        ] {
            let context = as_viewer(viewer);
            let (definition, newest_first) = long_listing(app).await;
            let result = read(app, &definition, 0, 1, &[LIVE_STAGE_ID], &context).await;
            assert_eq!(ids(&result), newest_first[..1]);
            assert!(result.has_next, "more rows follow");
        }
    });
}

/// The gather's own field takes the row's `type` key. The item's own type
/// still says which limits apply: the row is shown, as the gather asked for
/// it, without its limited field.
#[test]
fn a_row_that_hides_its_type_never_shows_a_limited_field() {
    run_test(async {
        let app = plain_app();
        let sfx = suffix();
        clean_up_after(app, &sfx);
        let item_type = format!("b507limit{sfx}");
        let salary = json!([{
            "field_name": "salary",
            "field_type": { "Text": { "max_length": null } },
            "label": "Salary",
            "settings": { "access": { "view": true } }
        }]);
        make_type_with(app, &item_type, "content", salary).await;
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields) \
             VALUES (gen_random_uuid(), $1, 'limited', $2, 1, 1, 1, '{\"salary\": \"90000\"}')",
        )
        .bind(&item_type)
        .bind(Uuid::nil())
        .execute(&app.db)
        .await
        .expect("seed the item");
        let listing = |fields: serde_json::Value| -> QueryDefinition {
            serde_json::from_value(json!({
                "base_table": "item", "item_type": item_type, "fields": fields
            }))
            .expect("the definition")
        };
        let context = as_viewer(anonymous(&["access content"]));
        let plain = listing(json!([{ "field_name": "id" }, { "field_name": "fields.salary" }]));
        let result = read(app, &plain, 20, 1, &[LIVE_STAGE_ID], &context).await;
        assert_eq!((result.items.len(), result.total), (1, 1));
        assert!(
            result.items[0].get("salary").is_none(),
            "{:?}",
            result.items
        );

        let hiding = listing(json!([
            { "field_name": "id" },
            { "field_name": "fields.salary" },
            { "field_name": "fields.event_kind", "label": "type" }
        ]));
        let result = read(app, &hiding, 20, 1, &[LIVE_STAGE_ID], &context).await;
        assert_eq!((result.items.len(), result.total), (1, 1));
        let row = result.items[0].as_object().expect("a row");
        assert!(!row.contains_key("salary"), "{row:?}");
        assert!(row.contains_key("type"), "{row:?}");
    });
}

/// Published items and drafts of a type of the test's own and of the type
/// whose drafts the plugin shows, read by a member who may see no draft
/// otherwise.
///
/// The listing names no type, so it is worded by every group type there is,
/// and its page links, bound to that wording, end when one is saved: a
/// database of its own keeps a neighbour from saving one half way.
#[test]
fn a_plugin_that_votes_on_access_keeps_the_scan() {
    run_test(async {
        let app = deciding_site("b507_votes").await;
        let sfx = suffix();
        clean_up_after(app, &sfx);
        let own = format!("b507vote{sfx}");
        make_type(app, &own, "content").await;
        let marker = format!("vote {sfx}");
        let (db, like) = (app.db.clone(), format!("{marker} %"));
        defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item WHERE title LIKE $1")
                .bind(&like)
                .execute(&db)
                .await
                .expect("remove the items");
        });
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields) \
             SELECT gen_random_uuid(), CASE WHEN n % 2 = 0 THEN $1 ELSE $2 END, \
                    $3 || ' ' || n, $4, CASE WHEN n % 7 = 0 THEN 0 ELSE 1 END, n, n, '{}' \
             FROM generate_series(1, $5) n",
        )
        .bind(&own)
        .bind(OPENED_TYPE)
        .bind(&marker)
        .bind(Uuid::nil())
        .bind(LONG)
        .execute(&app.db)
        .await
        .expect("seed the listing");
        let definition: QueryDefinition = serde_json::from_value(json!({
            "base_table": "item",
            "filters": [{ "field": "title", "operator": "contains", "value": marker }],
            "sorts": [{ "field": "created", "direction": "desc", "nulls": null }]
        }))
        .expect("the definition");

        let made: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM item WHERE title LIKE $1 ORDER BY created DESC")
                .bind(format!("{marker} %"))
                .fetch_all(&app.db)
                .await
                .expect("the listing");
        let items = Item::find_by_ids(&app.db, &made).await.expect("the items");
        let by_id: HashMap<Uuid, &Item> = items.iter().map(|i| (i.id, i)).collect();
        let member = UserContext::authenticated(Uuid::now_v7(), vec!["access content".to_string()]);
        let (mut allowed, mut drafts) = (Vec::new(), 0);
        for id in &made {
            let item = by_id[id];
            let seen = app.state.items().check_access(item, "view", &member);
            if seen.await.expect("the check") {
                drafts += usize::from(item.status == 0);
                allowed.push(*id);
            }
        }
        assert!(
            drafts > 0 && allowed.len() < made.len(),
            "the plugin shows some drafts and leaves others hidden"
        );

        let (inside, _) = statements(app, &definition, 1, &[LIVE_STAGE_ID], member.clone()).await;
        assert!(
            inside[0].starts_with("select jsonb_build_object")
                && !inside.iter().any(|s| s.contains("count(*)")),
            "a scan, then windows: {inside:#?}"
        );
        let (seen, pages) = walk(app, &definition, 20, member).await;
        assert!(pages[0].total_is_lower_bound && pages[0].total < 1_000);
        assert!(
            seen == allowed,
            "every allowed item once, newest first: {} of {}",
            seen.len(),
            allowed.len()
        );
    });
}
