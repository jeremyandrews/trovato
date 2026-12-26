#![allow(clippy::unwrap_used, clippy::expect_used)]
//! An anonymous visitor's item listing on a site whose plugins vote on item
//! access (B636a): one count and one page query where no vote could matter to
//! them, the rows and the total being exactly filter then paginate over
//! `ItemService::check_access`.
//!
//! A vote matters to a visitor who does not hold `access content`, and to one a
//! draft may be open to, by a wider role grant or by a group role: they keep
//! the access scan, and the plugins decide each draft.
//!
//! Requires Postgres and Redis; runs in CI.

mod common;
#[path = "gather_counted_seed/mod.rs"]
mod seed;

use common::{TestApp, run_test};
use seed::*;
use serde_json::json;
use trovato_kernel::gather::{QueryContext, QueryDefinition};
use trovato_kernel::models::Item;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// Where a plugin votes every way there is, an anonymous visitor's listing is
/// every published item `check_access` allows them, counted and paged by SQL;
/// and one a draft may be open to is shown every item it allows them, drafts
/// included, by the scan. Then the same again once a group role opens drafts to
/// the anonymous, on the one site.
#[test]
fn a_page_where_a_plugin_votes_is_filter_then_paginate() {
    run_test(async {
        let app = deciding_site("b636a_votes").await;
        Box::pin(pages_agree(app, Extra::Votes)).await;
        Box::pin(pages_agree(app, Extra::VotesAndOpenGroup)).await;
    });
}

/// The visitor's listing is counted whole.
#[test]
fn a_visitors_listing_past_the_scan_cap_pages_to_its_end_where_a_plugin_votes() {
    run_test(async {
        pages_to_its_end(deciding_app(), 50, 72).await;
    });
}

#[test]
fn a_visitors_page_is_one_count_and_one_page_query_where_a_plugin_votes() {
    run_test(async {
        one_count_and_one_page_query(deciding_app()).await;
    });
}

/// One published item and one draft of each type [`deciding_app`]'s plugin
/// votes on, and of a type of the test's own it is neutral about.
struct Voted {
    marker: String,
    /// The type the plugin is neutral about.
    own: String,
    sfx: String,
}

impl Voted {
    async fn new(app: &TestApp) -> Self {
        let sfx = suffix();
        clean_up_after(app, &sfx);
        let own = format!("b507own{sfx}");
        make_type(app, &own, "content").await;
        let voted = Self {
            marker: format!("voted {sfx}"),
            own,
            sfx,
        };
        remove_titled(app, &voted.marker);
        for (vote, item_type) in voted.types() {
            for (what, status) in [("published", 1_i16), ("draft", 0)] {
                sqlx::query(
                    "INSERT INTO item (id, type, title, author_id, status, created, changed, \
                                       fields) \
                     VALUES ($1, $2, $3, $4, $5, 1, 1, '{}')",
                )
                .bind(Uuid::now_v7())
                .bind(item_type)
                .bind(format!("{} {vote} {what}", voted.marker))
                .bind(Uuid::nil())
                .bind(status)
                .execute(&app.db)
                .await
                .expect("insert an item");
            }
        }
        voted
    }

    fn types(&self) -> [(&'static str, &str); 4] {
        [
            ("opened", OPENED_TYPE),
            ("granted", PLAIN_GRANT_TYPE),
            ("denied", DENIED_TYPE),
            ("neutral", &self.own),
        ]
    }

    /// The titles a listing of every type shows `viewer`, without the marker,
    /// sorted; and whether the scan read it.
    async fn listed(&self, app: &TestApp, viewer: &UserContext) -> (Vec<String>, bool) {
        self.listed_in(app, &as_viewer(viewer.clone())).await
    }

    async fn listed_in(&self, app: &TestApp, context: &QueryContext) -> (Vec<String>, bool) {
        let definition: QueryDefinition = serde_json::from_value(json!({
            "base_table": "item",
            "filters": [{ "field": "title", "operator": "contains", "value": self.marker }]
        }))
        .expect("the definition");
        let (result, inside, _) =
            profiled(app, &definition, 20, 1, &[LIVE_STAGE_ID], context).await;
        assert_eq!(result.total, result.items.len() as u64, "the total");
        let mut titles: Vec<String> = result
            .items
            .iter()
            .map(|row| row["title"].as_str().expect("a title"))
            .map(|title| title.replace(&format!("{} ", self.marker), ""))
            .collect();
        titles.sort();
        (titles, reads_by_scan(&inside))
    }

    /// Whether the item check allows `viewer` the draft of [`OPENED_TYPE`].
    async fn opened_draft_allowed(&self, app: &TestApp, viewer: &UserContext) -> bool {
        let id: Uuid = sqlx::query_scalar("SELECT id FROM item WHERE title = $1")
            .bind(format!("{} opened draft", self.marker))
            .fetch_one(&app.db)
            .await
            .expect("the draft's id");
        let items = Item::find_by_ids(&app.db, &[id]).await.expect("the draft");
        app.state
            .items()
            .check_access(&items[0], "view", viewer)
            .await
            .expect("the check")
    }
}

/// The published item of every type, the denied one too: the published fast
/// path decides it before any plugin is asked.
const EVERY_PUBLISHED: [&str; 4] = [
    "denied published",
    "granted published",
    "neutral published",
    "opened published",
];

/// [`EVERY_PUBLISHED`] and `drafts`, sorted.
fn published_and(drafts: &[&str]) -> Vec<String> {
    let mut all: Vec<String> = EVERY_PUBLISHED
        .iter()
        .chain(drafts)
        .map(|t| t.to_string())
        .collect();
    all.sort();
    all
}

/// A visitor who holds `access content` and nothing more: no vote on a draft
/// reaches the listing, though the item's own page opens the one the plugin
/// grants, so the page is counted by SQL.
#[test]
fn a_vote_on_a_draft_changes_nothing_for_the_plain_visitor() {
    run_test(async {
        OPEN_GROUPS.hold_shared().await;
        let app = deciding_app();
        reload_groups(app).await;
        let voted = Voted::new(app).await;
        let viewer = anonymous(&["access content"]);
        assert!(voted.opened_draft_allowed(app, &viewer).await);
        let (titles, scanned) = voted.listed(app, &viewer).await;
        assert_eq!(titles, published_and(&[]));
        assert!(!scanned);
    });
}

/// Without `access content` a visitor sees the published items a plugin
/// grants, so the scan asks it.
#[test]
fn a_visitor_without_access_content_keeps_the_scan() {
    run_test(async {
        OPEN_GROUPS.hold_shared().await;
        let app = deciding_app();
        reload_groups(app).await;
        let voted = Voted::new(app).await;
        let (titles, scanned) = voted.listed(app, &anonymous(&[])).await;
        assert_eq!(titles, ["granted published", "opened published"]);
        assert!(scanned);
    });
}

/// A read that names no viewer holds no permission, and its scan is not
/// narrowed to published items: the plugin is asked about each of them.
#[test]
fn a_read_with_no_viewer_keeps_the_scan() {
    run_test(async {
        let app = deciding_app();
        let voted = Voted::new(app).await;
        let (titles, scanned) = voted.listed_in(app, &QueryContext::default()).await;
        assert_eq!(
            titles,
            ["granted published", "opened draft", "opened published"]
        );
        assert!(scanned);
    });
}

/// A role grant on any type at all opens the visitor's listings to drafts:
/// the scan shows the one the plugin grants and no other.
#[test]
fn a_visitor_with_a_type_grant_keeps_the_scan_and_the_draft_a_plugin_grants() {
    run_test(async {
        let app = deciding_app();
        let voted = Voted::new(app).await;
        let viewer = anonymous(&["access content", "view any something_else"]);
        let (titles, scanned) = voted.listed(app, &viewer).await;
        assert_eq!(titles, published_and(&["opened draft"]));
        assert!(scanned);
    });
}

/// A visitor who may view any content sees every draft but the one a plugin
/// denies: only the scan asks the plugin.
#[test]
fn a_visitor_who_views_any_content_keeps_the_scan_and_never_sees_a_denied_draft() {
    run_test(async {
        let app = deciding_app();
        let voted = Voted::new(app).await;
        let viewer = anonymous(&["access content", "view any content"]);
        let (titles, scanned) = voted.listed(app, &viewer).await;
        assert_eq!(
            titles,
            published_and(&["granted draft", "neutral draft", "opened draft"])
        );
        assert!(scanned);
    });
}

/// A group type that opens its drafts to the anonymous opens a listing that
/// may hold its content to drafts, for a visitor who holds nothing but
/// `access content`: the scan shows the one the plugin grants, in no group.
#[test]
fn a_visitor_a_group_opens_drafts_to_keeps_the_scan_and_the_draft_a_plugin_grants() {
    run_test(async {
        OPEN_GROUPS.hold().await;
        let app = deciding_app();
        let voted = Voted::new(app).await;
        let group_type = format!("b507open{}", voted.sfx);
        make_open_group_type(app, &group_type, &[&voted.own]).await;
        reload_groups(app).await;
        let viewer = anonymous(&["access content"]);
        let (titles, scanned) = voted.listed(app, &viewer).await;
        assert_eq!(titles, published_and(&["opened draft"]));
        assert!(scanned);
    });
}
