#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Each comment has its own search entry (BG11 part 11): a search finds an item by
//! the words of its comments, reading the entry of each, and a write of a comment
//! leaves the item it is on alone.
//!
//! Requires Postgres and Redis (the shared `TestApp`).
//!
//! What the upgrade does is `comment_search_upgrade_test`; a field a plugin guards is in
//! `field_guard_comments_test`, a group's item in `group_listing_leak_test` and one a
//! plugin refuses in `search_plugin_access_test`.

mod common;
#[path = "common/comment_fields.rs"]
mod fields;

use common::comments::Seed;
use common::{TestApp, run_test, shared_app};
use fields::*;
use serde_json::{Value, json};
use trovato_kernel::models::comment::{CommentStatus, UpdateComment};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::search::{SearchFilter, SearchResults, SearchSort};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

/// No item.
const NOTHING: [Uuid; 0] = [];

fn visitor() -> UserContext {
    let mut visitor = UserContext::anonymous();
    visitor.permissions = vec!["access content".to_string(), "search content".to_string()];
    visitor
}

/// Words no other test has: `w("harbour")`.
fn own_words() -> impl Fn(&str) -> String {
    let of_this_test = suffix();
    move |word| format!("{word}{of_this_test}")
}

/// Every `{word}` of `text` as this test's own word.
fn told(text: &str, w: &impl Fn(&str) -> String) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some((before, after)) = rest.split_once('{') {
        let (word, after) = after.split_once('}').unwrap();
        out = format!("{out}{before}{}", w(word));
        rest = after;
    }
    out + rest
}

async fn comment(app: &TestApp, host: Uuid, parent: Option<Uuid>, body: &str) -> Uuid {
    let mut seed = Seed::new(host, Uuid::nil(), body);
    seed.parent = parent;
    seed.store(&app.db).await
}

async fn set_status(app: &TestApp, comment: Uuid, status: CommentStatus) {
    let change = UpdateComment {
        body: None,
        body_format: None,
        status: Some(status.as_i16()),
        subject: None,
    };
    app.state
        .comments()
        .update(comment, change, &admin())
        .await
        .expect("change the status")
        .expect("the comment is there");
}

/// What `viewer` finds on a page of `limit` from `offset`, among the items of `types`.
async fn search_page(
    app: &TestApp,
    viewer: &UserContext,
    types: &[&str],
    query: &str,
    sort: SearchSort,
    (limit, offset): (i64, i64),
) -> SearchResults {
    let visibility = app
        .state
        .items()
        .search_visibility(viewer, &[LIVE_STAGE_ID])
        .await;
    let filter = SearchFilter {
        types: types.iter().map(ToString::to_string).collect(),
        item_ids: None,
        sort,
    };
    app.state
        .search()
        .search_unrecorded_filtered(query, &visibility, &filter, limit, offset)
        .await
        .unwrap_or_else(|e| panic!("search {query}: {e:#}"))
}

/// The items `viewer` finds, in the order of their ids. The total is their number and
/// the types offered are theirs.
async fn found_by(app: &TestApp, viewer: &UserContext, types: &[&str], query: &str) -> Vec<Uuid> {
    let page = search_page(app, viewer, types, query, SearchSort::Relevance, (50, 0)).await;
    let mut ids: Vec<Uuid> = page.results.iter().map(|r| r.id).collect();
    assert_eq!(page.total, ids.len() as i64, "the total of {query}");
    ids.sort_unstable();
    if types.is_empty() {
        let visibility = app
            .state
            .items()
            .search_visibility(viewer, &[LIVE_STAGE_ID])
            .await;
        let offered = app
            .state
            .search()
            .filterable_types(query, &visibility)
            .await
            .expect("the types");
        let mut seen: Vec<String> = page.results.into_iter().map(|r| r.item_type).collect();
        seen.sort();
        seen.dedup();
        assert_eq!(offered, seen, "the types offered for {query}");
    }
    ids
}

async fn found(app: &TestApp, query: &str) -> Vec<Uuid> {
    found_by(app, &visitor(), &[], query).await
}

/// The items of `item_type` the search before this part finds for `tsquery`: each had
/// its thread's words in its own vector.
async fn found_folded(app: &TestApp, item_type: &str, tsquery: &str) -> Vec<Uuid> {
    sqlx::query_scalar(
        "SELECT h.id FROM item h WHERE h.type = $1 AND \
         setweight(to_tsvector('english', h.title), 'A') || setweight(to_tsvector('english', \
           COALESCE((SELECT string_agg(concat_ws(' ', NULLIF(c.title, ''), \
                            c.fields->'body'->>'value'), ' ' ORDER BY c.thread) \
                     FROM item c WHERE c.host_id = h.id AND c.kind = 1 AND c.status = 1), '')), 'D') \
         @@ to_tsquery('english', $2) ORDER BY h.id",
    )
    .bind(item_type)
    .bind(tsquery)
    .fetch_all(&app.db)
    .await
    .expect("search the old way")
}

// =============================================================================
// What a search finds
// =============================================================================

/// The words of an item and of its visible comments are searched together, piece by
/// piece, and every query finds the items it found when each held its thread's words, but
/// for a phrase that runs from one of them into the next.
#[test]
fn an_item_and_its_comments_are_searched_together() {
    run_test(async {
        let app = shared_app().await;
        let item_type = host_type(app, None).await;
        let w = own_words();
        let mut hosts = Vec::new();
        for (title, comments) in [
            ("{mystic}", vec!["{harbour}", "a {lantern} bright"]),
            ("{mystic} {harbour}", vec![]),
            ("plain", vec!["{mystic}", "{harbour}"]),
            ("quiet", vec!["by the {mystic} {harbour}"]),
            ("ends {mystic}", vec!["{harbour} starts"]),
            ("quiet {lantern}", vec![]),
            ("{mystic}", vec!["{spoiler}"]),
            ("{spoiler}", vec!["{mystic}", "{mystic}"]),
        ] {
            let host = host_of(app, &item_type, &told(title, &w)).await;
            for body in comments {
                comment(app, host, None, &told(body, &w)).await;
            }
            hosts.push(host);
        }
        // Query, as `to_tsquery` text, what it finds, and what the old search found
        // where that was something else.
        let cases: [(&str, &str, &[usize], Option<&[usize]>); 20] = [
            // A word in a comment only, and the same as the start of one.
            ("{harbour}", "{harbour}:*", &[0, 1, 2, 3, 4], None),
            ("harbo", "harbo:*", &[0, 1, 2, 3, 4], None),
            // Split between the item and a comment, and between two comments.
            (
                "{mystic} {harbour}",
                "{mystic}:* & {harbour}:*",
                &[0, 1, 2, 3, 4],
                None,
            ),
            (
                "{mystic} {harbour} {lantern}",
                "{mystic}:* & {harbour}:* & {lantern}:*",
                &[0],
                None,
            ),
            // A phrase is whole in one of them.
            (
                "\"{mystic} {harbour}\"",
                "{mystic} <-> {harbour}",
                &[1, 3],
                Some(&[0, 1, 2, 3, 4]),
            ),
            (
                "\"{mystic} {harbour}\" quiet",
                "({mystic} <-> {harbour}) & quiet:*",
                &[3],
                None,
            ),
            // A word left out is in none of them.
            (
                "{mystic} -{spoiler}",
                "{mystic}:* & !{spoiler}:*",
                &[0, 1, 2, 3, 4],
                None,
            ),
            (
                "{spoiler} -{mystic}",
                "{spoiler}:* & !{mystic}:*",
                &[],
                None,
            ),
            ("-{harbour}", "!{harbour}:*", &[5, 6, 7], None),
            (
                "-{harbour} -{spoiler}",
                "!{harbour}:* & !{spoiler}:*",
                &[5],
                None,
            ),
            (
                "{harbour} -\"{mystic} {harbour}\"",
                "{harbour}:* & !({mystic} <-> {harbour})",
                &[0, 2, 4],
                Some(&[]),
            ),
            (
                "{mystic} --{lantern}",
                "{mystic}:* & {lantern}:*",
                &[0],
                None,
            ),
            // `(a and b) or c`.
            (
                "{mystic} {lantern} or {spoiler}",
                "{mystic}:* & {lantern}:* | {spoiler}:*",
                &[0, 6, 7],
                None,
            ),
            (
                "{spoiler} or {mystic} {lantern}",
                "{spoiler}:* | {mystic}:* & {lantern}:*",
                &[0, 6, 7],
                None,
            ),
            (
                "{lantern} or {mystic} -{harbour}",
                "{lantern}:* | {mystic}:* & !{harbour}:*",
                &[0, 5, 6, 7],
                None,
            ),
            // A word too common to search for says nothing, wherever it stands.
            ("the {harbour}", "{harbour}:*", &[0, 1, 2, 3, 4], None),
            ("{harbour} -the", "{harbour}:*", &[0, 1, 2, 3, 4], None),
            ("the or {lantern}", "{lantern}:*", &[0, 5], None),
            ("\"of the\" {lantern}", "{lantern}:*", &[0, 5], None),
            (
                "{harbour} {nowhere}",
                "{harbour}:* & {nowhere}:*",
                &[],
                None,
            ),
        ];
        let mut wrong = Vec::new();
        for (query, tsquery, expected, before) in cases {
            let query = told(query, &w);
            let want = |some: &[usize]| {
                let mut ids: Vec<Uuid> = some.iter().map(|at| hosts[*at]).collect();
                ids.sort_unstable();
                ids
            };
            let before = before.unwrap_or(expected);
            let old = found_folded(app, &item_type, &told(tsquery, &w)).await;
            if old != want(before) {
                wrong.push(format!(
                    "{query}: the old search {old:?} not {before:?} of {hosts:?}"
                ));
            }
            for viewer in [visitor(), admin()] {
                let got = found_by(app, &viewer, &[&item_type], &query).await;
                if got != want(expected) {
                    wrong.push(format!("{query}: {got:?} not {expected:?} of {hosts:?}"));
                }
            }
        }
        assert!(wrong.is_empty(), "{}", wrong.join("\n"));

        let nothing = search_page(
            app,
            &visitor(),
            &[&item_type],
            "the -a",
            SearchSort::Relevance,
            (50, 0),
        )
        .await;
        assert!(nothing.no_terms && nothing.total == 0, "{nothing:?}");
    });
}

/// An item that holds every word itself stands before one that needs its comments,
/// whatever its boost, and the pages of every order hold each result once.
#[test]
fn the_pages_agree_and_an_item_with_every_word_comes_first() {
    run_test(async {
        let app = shared_app().await;
        let item_type = host_type(app, None).await;
        let w = own_words();
        let (mut whole, mut by_comment) = (Vec::new(), Vec::new());
        for n in 0..7 {
            let host = host_of(app, &item_type, &told("{mystic} thing", &w)).await;
            // Said often, which ranked it before the others when the words were its own.
            let said = vec![w("harbour"); 1 + n * 5].join(" ");
            comment(app, host, None, &said).await;
            comment(app, host, None, &said).await;
            by_comment.push(host);
        }
        for _ in 0..4 {
            let title = told("{mystic} then much else before {harbour}", &w);
            whole.push(host_of(app, &item_type, &title).await);
        }
        let query = told("{mystic} {harbour}", &w);
        for sort in SearchSort::ALL {
            let mut ids = Vec::new();
            for page in 0..5 {
                let window = (3, page * 3);
                let got = search_page(app, &visitor(), &[], &query, sort, window).await;
                assert_eq!(got.total, 11, "{sort:?}, page {page}");
                ids.extend(got.results.iter().map(|r| r.id));
            }
            let all = search_page(app, &visitor(), &[], &query, sort, (50, 0)).await;
            let at_once: Vec<Uuid> = all.results.iter().map(|r| r.id).collect();
            assert_eq!(ids, at_once, "{sort:?}");
            assert_eq!(ids.len(), 11, "{sort:?}");
            if sort == SearchSort::Relevance {
                assert!(
                    whole.iter().all(|id| ids[..4].contains(id)),
                    "{whole:?} first: {ids:?}"
                );
                // What a comment adds to how good a match is, is the same for each.
                let ranks: Vec<f32> = all.results[4..].iter().map(|r| r.rank).collect();
                assert!(
                    ranks.iter().all(|r| *r > 0.05 && *r == ranks[0]),
                    "{ranks:?}"
                );
            }
        }
    });
}

/// A comment nobody sees is found by nobody, and hiding one hides what answers it at
/// once.
#[test]
fn a_hidden_comment_and_the_replies_to_it_are_not_found() {
    run_test(async {
        let app = shared_app().await;
        let item_type = host_type(app, None).await;
        let w = own_words();
        let host = host_of(app, &item_type, "plain").await;
        for (word, status) in [
            ("spammed", CommentStatus::Spam),
            ("waiting", CommentStatus::Pending),
            ("hidden", CommentStatus::Unpublished),
        ] {
            let word = w(word);
            let mut seed = Seed::new(host, Uuid::nil(), &word);
            seed.status = status.as_i16();
            let id = seed.store(&app.db).await;
            assert_eq!(found(app, &word).await, NOTHING, "{status:?}");
            set_status(app, id, CommentStatus::Published).await;
            assert_eq!(found(app, &word).await, [host], "{status:?}, published");
            set_status(app, id, status).await;
            assert_eq!(found(app, &word).await, NOTHING, "{status:?} again");
        }

        let top = comment(app, host, None, &w("top")).await;
        let middle = comment(app, host, Some(top), &w("middle")).await;
        let leaf = comment(app, host, Some(middle), &w("leaf")).await;
        let beside = comment(app, host, None, &w("beside")).await;
        for hidden in [CommentStatus::Unpublished, CommentStatus::Spam] {
            set_status(app, top, hidden).await;
            for word in ["top", "middle", "leaf"] {
                assert_eq!(found(app, &w(word)).await, NOTHING, "{word}, {hidden:?}");
            }
            assert_eq!(found(app, &w("beside")).await, [host]);
            // One below it that is hidden and shown meanwhile stays out.
            set_status(app, middle, CommentStatus::Unpublished).await;
            set_status(app, top, CommentStatus::Published).await;
            assert_eq!(found(app, &w("top")).await, [host]);
            assert_eq!(found(app, &w("leaf")).await, NOTHING);
            set_status(app, middle, CommentStatus::Published).await;
            assert_eq!(found(app, &w("leaf")).await, [host]);
        }

        // What it says now, and nothing once it is gone.
        let change = UpdateComment {
            body: Some(w("rewritten")),
            body_format: None,
            status: None,
            subject: Some(Some(w("subject"))),
        };
        let comments = app.state.comments();
        comments.update(leaf, change, &admin()).await.unwrap();
        assert_eq!(found(app, &w("leaf")).await, NOTHING);
        assert_eq!(found(app, &w("rewritten")).await, [host]);
        assert_eq!(found(app, &w("subject")).await, [host]);
        comments.delete(beside, &admin()).await.unwrap();
        assert_eq!(found(app, &w("beside")).await, NOTHING);
        comments.delete(top, &admin()).await.unwrap();
        for word in ["top", "middle", "rewritten"] {
            assert_eq!(
                found(app, &w(word)).await,
                NOTHING,
                "{word}, its thread gone"
            );
        }
    });
}

/// A comment with too many replies for one write is hidden and shown at once all the same:
/// no search finds a reply until the queue has made its entry again.
#[test]
fn a_thread_too_large_for_one_write_is_hidden_at_once() {
    run_test(async {
        let app = shared_app().await;
        let item_type = host_type(app, None).await;
        let w = own_words();
        let host = host_of(app, &item_type, "plain").await;
        let top = comment(app, host, None, &w("top")).await;
        comment(app, host, Some(top), &w("leaf")).await;
        let beside = comment(app, host, None, &w("beside")).await;
        // With the leaf one more than a write makes again. They wait for a moderator, which
        // is quicker to store.
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                               stage_id, tenant_id, item_group_id, language, host_id, thread) \
             SELECT md5(t.id::text || n)::uuid, t.type, '', t.author_id, 2, t.created, t.changed, \
                    '{}', t.stage_id, t.tenant_id, md5(t.id::text || n)::uuid, t.language, \
                    t.host_id, t.thread || '.zz' || lpad(n::text, 6, '0') \
             FROM item t, generate_series(1, 10000) n WHERE t.id = $1",
        )
        .bind(top)
        .execute(&app.db)
        .await
        .expect("10,000 replies");
        let cron = app.state.cron();
        let entry = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT count(*) FROM item WHERE host_id = $1 AND search_vector <> ''",
            )
            .bind(host)
            .fetch_one(&app.db)
            .await
            .unwrap()
        };
        assert_eq!(found(app, &w("leaf")).await, [host]);

        set_status(app, top, CommentStatus::Spam).await;
        assert_eq!(entry().await, 2, "the reply's entry waits");
        assert_eq!(found(app, &w("leaf")).await, NOTHING);
        assert_eq!(found(app, &w("beside")).await, [host]);
        // Another test's run may be at it.
        while entry().await == 2 {
            cron.drain_comment_entries().await.unwrap();
        }
        assert_eq!(entry().await, 1, "the one beside it");

        set_status(app, top, CommentStatus::Published).await;
        assert_eq!(found(app, &w("top")).await, [host]);
        assert_eq!(
            found(app, &w("leaf")).await,
            NOTHING,
            "until its entry is made"
        );
        // Hidden and shown again before the queue comes to it.
        set_status(app, top, CommentStatus::Unpublished).await;
        set_status(app, top, CommentStatus::Published).await;
        set_status(app, beside, CommentStatus::Unpublished).await;
        while found(app, &w("leaf")).await.is_empty() {
            cron.drain_comment_entries().await.unwrap();
        }
        assert_eq!(found(app, &w("leaf")).await, [host]);
        assert_eq!(found(app, &w("beside")).await, NOTHING);
    });
}

/// A stage beside Live, removed when the test ends.
async fn another_stage(app: &TestApp) -> Uuid {
    let (id, name) = (Uuid::now_v7(), format!("bg11p11-{}", suffix()));
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM stage_config WHERE tag_id = $1",
            "DELETE FROM category_tag WHERE id = $1",
        ] {
            sqlx::query(sql).bind(id).execute(&pool).await.unwrap();
        }
    });
    sqlx::query(
        "WITH tag AS (INSERT INTO category_tag (id, category_id, label, weight, created, changed) \
                      VALUES ($1, 'stages', $2, 0, 0, 0)) \
         INSERT INTO stage_config (tag_id, machine_name, visibility, is_default) \
         VALUES ($1, $2, 'internal', false)",
    )
    .bind(id)
    .bind(name)
    .execute(&app.db)
    .await
    .expect("another stage");
    id
}

/// A comment on an item its reader may not see says nothing of it: not as a result, in
/// the total or among the types. And no comment is a result, for the administrator
/// either.
#[test]
fn a_comment_tells_nothing_of_an_item_its_reader_may_not_see() {
    run_test(async {
        let app = shared_app().await;
        // Before the items, so that it goes after them.
        let stage = another_stage(app).await;
        let item_type = host_type(app, None).await;
        let w = own_words();
        let mut hosts = Vec::new();
        for title in ["seen", "draft", "staged"] {
            let host = host_of(app, &item_type, title).await;
            comment(app, host, None, &w("harbour")).await;
            hosts.push(host);
        }
        let draft = serde_json::from_value(json!({ "status": 0 })).unwrap();
        let items = app.state.items();
        items.update(hosts[1], draft, &admin()).await.unwrap();
        sqlx::query("UPDATE item SET stage_id = $2 WHERE id = $1")
            .bind(hosts[2])
            .bind(stage)
            .execute(&app.db)
            .await
            .unwrap();
        assert_eq!(found(app, &w("harbour")).await, [hosts[0]]);
        let page = search_page(
            app,
            &admin(),
            &[],
            &w("harbour"),
            SearchSort::Relevance,
            (50, 0),
        )
        .await;
        assert!(
            page.results.iter().all(|r| r.item_type == item_type),
            "no comment: {page:?}"
        );
        assert_eq!(page.total, 2, "the draft too: {page:?}");

        let draft = serde_json::from_value(json!({ "status": 0 })).unwrap();
        items.update(hosts[0], draft, &admin()).await.unwrap();
        assert_eq!(found(app, &w("harbour")).await, NOTHING);
    });
}

/// Every switch that leaves comments out of search does at once, and writes no comment.
#[test]
fn each_switch_leaves_the_comments_out_at_once() {
    run_test(async {
        let app = shared_app().await;
        let comments = comment_type(app, &[]).await;
        let item_type = host_type(app, Some(&comments)).await;
        let w = own_words();
        let host = host_of(app, &item_type, &w("title")).await;
        comment(app, host, None, &w("harbour")).await;
        let settings: Value = sqlx::query_scalar("SELECT settings FROM item_type WHERE type = $1")
            .bind(&item_type)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let written = || async {
            sqlx::query_scalar::<_, String>(
                "SELECT string_agg(xmin::text || ctid::text, ' ' ORDER BY id) FROM item \
                 WHERE host_id = $1",
            )
            .bind(host)
            .fetch_one(&app.db)
            .await
            .unwrap()
        };
        // As a save of the type does, whose own items may be searched another way.
        let save = |settings: Value| {
            let item_type = item_type.clone();
            async move {
                let types = app.state.content_types();
                types
                    .replace(&item_type, &item_type, None, settings)
                    .await
                    .unwrap();
                let search = app.state.search();
                search.reindex_own_type(&item_type).await.unwrap();
            }
        };
        let before = written().await;
        for (key, off, titles) in [
            ("search", json!({ "comments": false }), vec![host]),
            ("search", json!({ "include": false }), vec![]),
            ("has_page", json!(false), vec![]),
            ("comment_mode", json!("hidden"), vec![host]),
        ] {
            let mut switched = settings.clone();
            switched[key] = off.clone();
            save(switched).await;
            assert_eq!(found(app, &w("harbour")).await, NOTHING, "{key}: {off}");
            assert_eq!(found(app, &w("title")).await, titles, "{key}: {off}");
            // An excluded word of a comment that is not searched leaves nothing out.
            let without = told("{title} -{harbour}", &w);
            assert_eq!(found(app, &without).await, titles, "{key}: {off}");
            save(settings.clone()).await;
            assert_eq!(found(app, &w("harbour")).await, [host], "{key} on again");
        }
        // The item's own setting, which decides over its type's.
        for (mode, finds) in [("hidden", false), ("closed", true), ("open", true)] {
            sqlx::query("UPDATE item SET comment_mode = $2 WHERE id = $1")
                .bind(host)
                .bind(mode)
                .execute(&app.db)
                .await
                .unwrap();
            let got = found(app, &w("harbour")).await;
            assert_eq!(!got.is_empty(), finds, "the item's comments {mode}");
        }
        let mut hidden = settings.clone();
        hidden["comment_mode"] = json!("hidden");
        save(hidden).await;
        assert_eq!(
            found(app, &w("harbour")).await,
            [host],
            "open on the item, hidden on its type"
        );
        assert_eq!(written().await, before, "no comment was written");
    });
}

// =============================================================================
// What a comment's entry holds
// =============================================================================

/// A comment is found by what everybody who reads it is shown, and by nothing else: no
/// field limited to a role, no link to an item, no value its type has no field for, and
/// nothing of a deleted one.
#[test]
fn a_comment_is_found_only_by_what_everybody_is_shown() {
    run_test(async {
        let app = shared_app().await;
        // `mood` is limited to a role.
        let s = secret(app).await;
        let types = app.state.content_types();
        for (name, kind) in [("note", "text"), ("see", "link"), ("sees", "link")] {
            types
                .add_field(&s.comments, name, name, kind)
                .await
                .expect("a field");
        }
        let w = own_words();
        let item = |title: &str| json!({ "target_item": s.host, "title": w(title) });
        let holds = json!({
            "mood": w("limited"),
            "note": w("noted"),
            "see": item("linked"),
            "sees": [{ "uri": "https://example.com/", "title": w("away") }, item("among")],
            "nobody": w("undeclared"),
        });
        let store = |fields: Value| async move {
            sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
                .bind(s.comment)
                .bind(fields)
                .execute(&app.db)
                .await
                .unwrap();
        };
        store(holds).await;
        let hidden = ["limited", "linked", "among", "undeclared"];
        let shown = ["noted", "away"];
        // A gather of the items and one of the comments, each with a search.
        let mut listings = Vec::new();
        for kind in ["content", "comment"] {
            let asked = json!({ "field": "search_vector", "operator": "full_text_search",
                                "value": null, "exposed": true });
            let listed = json!({ "base_table": "item", "kinds": [kind], "filters": [asked] });
            listings.push(gather(app, listed).await);
        }
        for cookies in [&s.outsider.1, &s.reader.1, &administrator(app).await] {
            for (word, all) in hidden
                .map(|h| (h, false))
                .into_iter()
                .chain(shown.map(|s| (s, true)))
            {
                let word = w(word);
                let html = page(app, cookies, &format!("/search?q={word}&engine=server")).await;
                let has = html.contains(&format!("/item/{}", s.host));
                assert_eq!(has, all, "{word}: {html}");
                for listing in &listings {
                    let asked = format!("/api/v1/query/{listing}/execute?search_vector={word}");
                    let listed: Value =
                        serde_json::from_str(&page(app, cookies, &asked).await).unwrap();
                    assert_eq!(listed["total"], json!(i32::from(all)), "{word}: {listed}");
                }
            }
        }

        // A field that goes takes its words out.
        types
            .delete_field(&s.comments, "note")
            .await
            .expect("remove it");
        assert_eq!(found(app, &w("noted")).await, NOTHING);
        // And one that is limited, for everybody.
        let limits = trovato_kernel::content::field_limits::FieldLimits {
            view: true,
            edit: true,
        };
        types
            .set_field_limits(&s.comments, &[("sees".to_string(), limits)])
            .await
            .expect("limit the field");
        assert_eq!(found(app, &w("away")).await, NOTHING);

        store(json!({ "body": { "value": w("erased"), "format": "plain_text" } })).await;
        assert_eq!(found(app, &w("erased")).await, [s.host]);
        store(json!({ "tombstone": true })).await;
        assert_eq!(found(app, &w("erased")).await, NOTHING, "a deleted comment");
    });
}

/// A comment type has no search settings: what a comment says weighs the same in every
/// field, and the switch for comments is the type's they are on.
#[test]
fn a_comment_type_has_no_search_settings() {
    run_test(async {
        let app = shared_app().await;
        let comments = comment_type(app, &[text("note", "Note")]).await;
        let item_type = host_type(app, Some(&comments)).await;
        let boss = administrator(app).await;
        let of = |name: &str| format!("/admin/structure/types/{name}/search");
        page(app, &boss, &of(&item_type)).await;
        for path in ["", "/restore", "/note/delete"] {
            let answer = get(app, &boss, &format!("{}{path}", of(&comments))).await;
            assert_eq!(answer.status, 404, "{path}: {}", answer.html);
        }
        let all = page(app, &boss, "/admin/config/search").await;
        assert!(all.contains(&of(&item_type)), "{all}");
        assert!(!all.contains(&of(&comments)), "{all}");
    });
}

// =============================================================================
// What a write touches
// =============================================================================

/// How many rows one statement of a comment write changes, by table.
async fn rows_changed(app: &TestApp, sql: &str, id: Uuid) -> Vec<(String, i64)> {
    let mut tx = app.db.begin().await.unwrap();
    // Of this statement: the connection may hold counts it has not reported yet.
    let count = "SELECT relname::text, n_tup_ins + n_tup_upd + n_tup_del \
                 FROM pg_stat_xact_user_tables ORDER BY 1";
    let before: Vec<(String, i64)> = sqlx::query_as(count).fetch_all(&mut *tx).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(sql.to_string()))
        .bind(id)
        .execute(&mut *tx)
        .await
        .unwrap();
    let after: Vec<(String, i64)> = sqlx::query_as(count).fetch_all(&mut *tx).await.unwrap();
    tx.rollback().await.unwrap();
    after
        .into_iter()
        .zip(before)
        .map(|((table, after), (_, before))| (table, after - before))
        .filter(|(_, changed)| *changed > 0)
        .collect()
}

/// A comment is written on its own: the item, its vector and the comments beside it are
/// as they were, and the item alone is queued for the static index. What a write touches
/// does not grow with the thread.
#[test]
fn a_comment_write_leaves_the_item_and_the_other_comments_alone() {
    run_test(async {
        let app = shared_app().await;
        let item_type = host_type(app, None).await;
        let mut touched = Vec::new();
        for (n, thread) in [(10, "a small thread"), (10_000, "a large one")] {
            let host = host_of(app, &item_type, thread).await;
            sqlx::query(
                "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                                   stage_id, tenant_id, host_id, thread, kind) \
                 SELECT gen_random_uuid(), 'comment', '', h.author_id, 1, n, n, \
                        jsonb_build_object('body', jsonb_build_object('value', 'word' || n, \
                                           'format', 'plain_text')), \
                        h.stage_id, h.tenant_id, h.id, lpad(n::text, 8, '0'), 1 \
                 FROM item h, generate_series(1, $2) n WHERE h.id = $1",
            )
            .bind(host)
            .bind(n)
            .execute(&app.db)
            .await
            .expect("a thread");
            let state = || async {
                sqlx::query_as::<_, (String, String, String)>(
                    "SELECT h.xmin::text || h.ctid::text, COALESCE(h.search_vector::text, ''), \
                       (SELECT md5(string_agg(c.xmin::text || c.ctid::text, ' ' ORDER BY c.id)) \
                        FROM item c WHERE c.host_id = h.id AND c.thread < 'a') \
                     FROM item h WHERE h.id = $1",
                )
                .bind(host)
                .fetch_one(&app.db)
                .await
                .unwrap()
            };
            let before = state().await;
            let since: i64 =
                sqlx::query_scalar("SELECT COALESCE(max(seq), 0) FROM search_index_queue")
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            let new: Uuid = Uuid::now_v7();
            sqlx::query(
                "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                                   stage_id, tenant_id, host_id, thread, kind) \
                 SELECT $2, 'comment', '', author_id, 1, 1, 1, \
                        '{\"body\": {\"value\": \"late\"}}', stage_id, tenant_id, id, 'z', 1 \
                 FROM item WHERE id = $1",
            )
            .bind(host)
            .bind(new)
            .execute(&app.db)
            .await
            .expect("one more");
            assert_eq!(state().await, before, "{n}");
            let queued: Vec<Uuid> = sqlx::query_scalar(
                "SELECT q.item_id FROM search_index_queue q JOIN item i ON i.id = q.item_id \
                 WHERE q.seq > $1 AND (i.id = $2 OR i.host_id = $2)",
            )
            .bind(since)
            .bind(host)
            .fetch_all(&app.db)
            .await
            .unwrap();
            assert_eq!(queued, [host], "{n}");
            touched.push(
                [
                    "UPDATE item SET fields = '{\"body\": {\"value\": \"other\"}}' WHERE id = $1",
                    "UPDATE item SET status = 3 WHERE id = $1",
                    "DELETE FROM item WHERE id = $1",
                ]
                .map(|sql| rows_changed(app, sql, new)),
            );
        }
        let mut counts = Vec::new();
        for writes in touched {
            let mut of_thread = Vec::new();
            for write in writes {
                of_thread.push(write.await);
            }
            counts.push(of_thread);
        }
        let one = vec![
            ("item".to_string(), 1),
            ("search_index_queue".to_string(), 1),
        ];
        assert_eq!(counts[0], vec![one.clone(), one.clone(), one]);
        assert_eq!(
            counts[0], counts[1],
            "the same in a thread of 10 and of 10,000"
        );
    });
}

// =============================================================================
// What a change of a type does to the entries
// =============================================================================

/// Of the kinds besides content none is found by its comments: who switches the comments
/// of its type off is asked of content types alone.
#[test]
fn a_listing_of_another_kind_finds_nothing_by_comments() {
    run_test(async {
        let app = shared_app().await;
        let name = format!("bg11p11_m{}", suffix());
        forget_type(app, &name);
        let settings = json!({
            "fields": [{ "field_name": "file", "field_type": "File", "label": "File" }],
            "media": { "source": "file", "source_field": "file" },
            "search": { "comments": false }, "comment_mode": "hidden",
        });
        let input = serde_json::from_value(json!({
            "type_name": name, "label": name, "has_title": true, "plugin": "core",
            "settings": settings, "kind": "media",
        }))
        .unwrap();
        trovato_kernel::models::ItemType::upsert(&app.db, input)
            .await
            .expect("a media type");
        let w = own_words();
        let media = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO item (id, type, title, status, author_id, created, changed, stage_id, \
                               fields, language) \
             VALUES ($1, $2, $3, 1, $4, 1, 1, $5, '{}', 'en')",
        )
        .bind(media)
        .bind(&name)
        .bind(w("title"))
        .bind(Uuid::nil())
        .bind(LIVE_STAGE_ID)
        .execute(&app.db)
        .await
        .expect("a media item");
        comment(app, media, None, &w("harbour")).await;
        let asked = json!({ "field": "search_vector", "operator": "full_text_search",
                            "value": null, "exposed": true });
        let listed = json!({ "base_table": "item", "kinds": ["media"], "filters": [asked] });
        let listing = gather(app, listed).await;
        let boss = administrator(app).await;
        for (word, total) in [("title", 1), ("harbour", 0)] {
            let word = w(word);
            let asked = format!("/api/v1/query/{listing}/execute?search_vector={word}");
            let listed: Value = serde_json::from_str(&page(app, &boss, &asked).await).unwrap();
            assert_eq!(listed["total"], json!(total), "{word}: {listed}");
        }
    });
}

/// Make comment `id` one of the type `of`, with `fields` as they are.
async fn give(app: &TestApp, id: Uuid, of: &str, fields: Value) {
    sqlx::query("UPDATE item SET type = $3, fields = fields || $2 WHERE id = $1")
        .bind(id)
        .bind(fields)
        .bind(of)
        .execute(&app.db)
        .await
        .expect("give the comment a value");
}

/// A comment type put back as shipped, or whose copy is deleted, takes the words of the
/// fields it loses out of the entries as it does: nothing else has to run after it.
#[test]
fn a_type_put_back_takes_the_words_of_its_fields_with_it() {
    run_test(async {
        let app = shared_app().await;
        let w = own_words();
        for restores in [true, false] {
            let comments = comment_type(app, &[]).await;
            let item_type = host_type(app, Some(&comments)).await;
            let host = host_of(app, &item_type, "plain").await;
            let types = app.state.content_types();
            types
                .add_field(&comments, "note", "Note", "text")
                .await
                .unwrap();
            let id = comment(app, host, None, &w("body")).await;
            let word = w(if restores { "restored" } else { "deleted" });
            give(app, id, &comments, json!({ "note": word })).await;
            assert_eq!(found(app, &word).await, [host]);
            let model = trovato_kernel::models::ItemType::find_by_type(&app.db, &comments);
            assert!(model.await.unwrap().is_some());
            if restores {
                let lost = trovato_kernel::models::ItemType::restore(&app.db, &comments).await;
                assert_eq!(lost.unwrap().unwrap(), ["note"]);
            } else {
                let gone = trovato_kernel::models::ItemType::delete(&app.db, &comments).await;
                assert!(gone.unwrap(), "the site's copy");
            }
            assert_eq!(found(app, &word).await, NOTHING, "{word}");
            assert!(found(app, &w("body")).await.contains(&host));
        }
    });
}

/// Wait until `done`, or until a statement waits for the transaction of `pid`; whether it
/// waits.
async fn blocked_by(app: &TestApp, pid: i32, done: impl Fn() -> bool) -> bool {
    while !done() {
        let waits: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_stat_activity \
                            WHERE $1 = ANY(pg_blocking_pids(pid)))",
        )
        .bind(pid)
        .fetch_one(&app.db)
        .await
        .unwrap();
        if waits {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    false
}

async fn pid_of(conn: &mut sqlx::PgConnection) -> i32 {
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(conn)
        .await
        .unwrap()
}

/// A comment published while its type loses a field is not left with the words of it: of
/// the two, the one that comes second waits for the other.
#[test]
fn a_comment_published_while_its_type_changes_keeps_no_word_of_it() {
    run_test(async {
        let app: &'static TestApp = shared_app().await;
        let w = own_words();
        let comments = comment_type(app, &[]).await;
        let item_type = host_type(app, Some(&comments)).await;
        let host = host_of(app, &item_type, "plain").await;
        let types = app.state.content_types();
        types
            .add_field(&comments, "note", "Note", "text")
            .await
            .unwrap();
        let id = comment(app, host, None, &w("body")).await;
        give(app, id, &comments, json!({ "note": w("noted") })).await;
        set_status(app, id, CommentStatus::Pending).await;

        // The write of the comment stops after it wrote its row, at the host's place in
        // the queue of the static index.
        let mut gate = app.db.begin().await.unwrap();
        sqlx::query("SELECT search_index_queue_put($1, NULL, 1::smallint, 'comment')")
            .bind(host)
            .execute(&mut *gate)
            .await
            .unwrap();
        let held = pid_of(&mut gate).await;
        let publishes = tokio::spawn(set_status(app, id, CommentStatus::Published));
        assert!(blocked_by(app, held, || publishes.is_finished()).await);
        let writer: i32 = sqlx::query_scalar(
            "SELECT pid FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)) LIMIT 1",
        )
        .bind(held)
        .fetch_one(&app.db)
        .await
        .unwrap();
        let named = comments.clone();
        let changes = tokio::spawn(async move {
            app.state
                .content_types()
                .delete_field(&named, "note")
                .await
                .expect("remove the field");
        });
        blocked_by(app, writer, || changes.is_finished()).await;
        gate.rollback().await.unwrap();
        publishes.await.unwrap();
        changes.await.unwrap();
        assert_eq!(found(app, &w("body")).await, [host]);
        assert_eq!(found(app, &w("noted")).await, NOTHING);
        entries_made(app, &comments).await;
        assert_eq!(found(app, &w("noted")).await, NOTHING, "in its entry");
    });
}

/// A comment that somebody holds to write it does not stop, nor is ended by, an import
/// that changes its type: the import locks no comment, as it holds their type alone.
#[test]
fn an_import_of_a_comment_type_waits_for_no_comment_that_waits_for_it() {
    run_test(async {
        let app: &'static TestApp = shared_app().await;
        let w = own_words();
        let comments = comment_type(app, &[]).await;
        let item_type = host_type(app, Some(&comments)).await;
        let host = host_of(app, &item_type, "plain").await;
        let types = app.state.content_types();
        types
            .add_field(&comments, "note", "Note", "text")
            .await
            .unwrap();
        let id = comment(app, host, None, &w("body")).await;
        give(app, id, &comments, json!({})).await;
        for drops in [false, true] {
            let stored = trovato_kernel::models::ItemType::find_by_type(&app.db, &comments);
            let mut file = stored.await.unwrap().expect("the comment type");
            let fields = file.settings["fields"].as_array_mut().unwrap();
            if drops {
                fields.retain(|field| field["field_name"] != "note");
            } else {
                let note = fields.iter_mut().find(|f| f["field_name"] == "note");
                note.unwrap()["label"] = json!("Another label");
            }

            let mut edit = app.db.begin().await.unwrap();
            sqlx::query("SELECT 1 FROM item WHERE id = $1 FOR UPDATE")
                .bind(id)
                .execute(&mut *edit)
                .await
                .unwrap();
            let edits = pid_of(&mut edit).await;
            let imports = tokio::spawn(async move {
                let file = trovato_kernel::config_storage::ConfigEntity::ItemType(file);
                app.config_storage().save(&file).await
            });
            blocked_by(app, edits, || imports.is_finished()).await;
            let edited = sqlx::query("UPDATE item SET fields = fields || $2 WHERE id = $1")
                .bind(id)
                .bind(json!({ "body": { "value": w("edited"), "format": "plain_text" } }))
                .execute(&mut *edit)
                .await;
            edited.expect("the comment is written");
            edit.commit().await.unwrap();
            imports.await.unwrap().expect("the type is imported");
        }
        types.reload_from_db().await.unwrap();
        assert_eq!(found(app, &w("edited")).await, [host]);
    });
}

/// The same of a comment that is new, when the site changes a shipped type for the first
/// time: there is no row of the site's own yet that the comment could hold.
#[test]
fn a_comment_posted_while_its_type_is_first_changed_keeps_no_word_of_it() {
    use trovato_kernel::content::comment_kind::{ImportedComment, place_import};
    run_test(async {
        let app: &'static TestApp = shared_app().await;
        let w = own_words();
        let comments = comment_type(app, &[text("note", "Note")]).await;
        // As shipped.
        sqlx::query("DELETE FROM site_item_type WHERE type = $1")
            .bind(&comments)
            .execute(&app.db)
            .await
            .unwrap();
        sqlx::query("UPDATE item_type SET template = FALSE WHERE type = $1")
            .bind(&comments)
            .execute(&app.db)
            .await
            .unwrap();
        let item_type = host_type(app, Some(&comments)).await;
        let host = host_of(app, &item_type, "plain").await;
        let fields = json!({ "body": { "value": w("body"), "format": "plain_text" },
                             "note": w("noted") });
        let mut posts = app.db.begin().await.unwrap();
        place_import(
            &mut posts,
            &ImportedComment {
                id: Uuid::now_v7(),
                host_id: host,
                item_type: &comments,
                parent_id: None,
                author_id: Uuid::nil(),
                title: "",
                fields: &fields,
                status: 1,
                created: 1,
                changed: 1,
            },
        )
        .await
        .expect("a comment");
        let writer = pid_of(&mut posts).await;
        let named = comments.clone();
        let changes = tokio::spawn(async move {
            app.state
                .content_types()
                .delete_field(&named, "note")
                .await
                .expect("remove the field");
        });
        blocked_by(app, writer, || changes.is_finished()).await;
        posts.commit().await.unwrap();
        changes.await.unwrap();
        assert_eq!(found(app, &w("body")).await, [host]);
        assert_eq!(found(app, &w("noted")).await, NOTHING);
        entries_made(app, &comments).await;
        assert_eq!(found(app, &w("noted")).await, NOTHING, "in its entry");
    });
}

/// The words of the entry of `comment`.
async fn entry(app: &TestApp, comment: Uuid) -> String {
    sqlx::query_scalar("SELECT search_vector::text FROM item WHERE id = $1")
        .bind(comment)
        .fetch_one(&app.db)
        .await
        .expect("the entry")
}

/// Let cron make the entries of the comments of `comment_type` that wait.
async fn entries_made(app: &TestApp, comment_type: &str) {
    loop {
        app.state.cron().drain_comment_entries().await.unwrap();
        let waits: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM comment_search_fields WHERE type = $1)",
        )
        .bind(comment_type)
        .fetch_one(&app.db)
        .await
        .unwrap();
        if !waits {
            return;
        }
        // Another test's run is at it.
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
}

/// Limiting a field of a comment type writes no comment, however many there are: the
/// search leaves its words out from then on, and cron writes the entries that hold them.
#[test]
fn limiting_a_field_hides_its_words_at_once_and_writes_the_entries_later() {
    run_test(async {
        let app = shared_app().await;
        let w = own_words();
        let comments = comment_type(app, &[text("note", "Note")]).await;
        let item_type = host_type(app, Some(&comments)).await;
        let host = host_of(app, &item_type, "plain").await;
        let id = comment(app, host, None, &w("body")).await;
        give(app, id, &comments, json!({ "note": w("noted") })).await;
        let without = comment(app, host, None, &w("other")).await;
        give(app, without, &comments, json!({})).await;
        let (name, _) = common::owned_login(app, "bg11p11-boss", true).await;
        let boss: Uuid = sqlx::query_scalar("SELECT id FROM users WHERE name = $1")
            .bind(&name)
            .fetch_one(&app.db)
            .await
            .unwrap();
        let raw = common::tool_token(app, boss).await;
        let written = async || -> Vec<String> {
            sqlx::query_scalar("SELECT xmin::text FROM item WHERE id = ANY($1) ORDER BY id")
                .bind([id, without])
                .fetch_all(&app.db)
                .await
                .unwrap()
        };
        let before = written().await;
        // What another test's cron does is not told apart from what the change does: this
        // holds cron off.
        let mut gate = app.db.begin().await.unwrap();
        sqlx::query("SELECT pg_advisory_xact_lock(hashtextextended('comment_search_fields', 0))")
            .execute(&mut *gate)
            .await
            .unwrap();
        let input = json!({ "content_type": comments, "rules": [
            { "field": "note", "operation": "view", "anyone": false },
            { "field": "note", "operation": "edit", "anyone": false }] });
        let (status, told) = common::call_tool(app, &raw, "field_access_set", input).await;
        assert!(status.is_success(), "{status} {told}");
        assert_eq!(written().await, before, "the change wrote a comment");
        assert!(entry(app, id).await.contains(&w("noted")));

        let noted = w("noted");
        for viewer in [visitor(), admin()] {
            for (query, hosts) in [
                (noted.clone(), &NOTHING[..]),
                (format!("{noted} {}", w("body")), &NOTHING[..]),
                // That it is there is not told by what is left out, either.
                (format!("{} -{noted}", w("body")), &[host][..]),
                (w("body"), &[host][..]),
                (w("other"), &[host][..]),
            ] {
                assert_eq!(found_by(app, &viewer, &[], &query).await, hosts, "{query}");
            }
        }
        // One written now has none of it, and waits for nothing.
        let later = comment(app, host, None, &w("later")).await;
        give(app, later, &comments, json!({ "note": w("noted") })).await;
        assert!(!entry(app, later).await.contains(&w("noted")));

        gate.rollback().await.unwrap();
        entries_made(app, &comments).await;
        let after = written().await;
        assert_ne!(after[0], before[0], "the entry was not made again");
        assert_eq!(
            after[1], before[1],
            "a comment without the field was written"
        );
        assert!(!entry(app, id).await.contains(&w("noted")));
        assert_eq!(found(app, &noted).await, NOTHING);
        assert_eq!(found(app, &w("body")).await, [host]);
    });
}

/// An excluded word is looked for in the comments of each item found while they are few,
/// and by the index when they are many: the same items are left out.
#[test]
fn a_word_is_excluded_from_many_as_from_few() {
    run_test(async {
        let app = shared_app().await;
        let item_type = host_type(app, None).await;
        let w = own_words();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields, \
                               stage_id, language) \
             SELECT gen_random_uuid(), $1, $2, $3, 1, 1, 1, '{}', $4, 'en' \
             FROM generate_series(1, 2100)",
        )
        .bind(&item_type)
        .bind(told("{many} thing", &w))
        .bind(Uuid::nil())
        .bind(LIVE_STAGE_ID)
        .execute(&app.db)
        .await
        .expect("many items");
        let mut hosts = Vec::new();
        for title in [
            "{many} {few}",
            "{many} {few}",
            "{many} {few} {spoiler}",
            "{many} {few}",
        ] {
            hosts.push(host_of(app, &item_type, &told(title, &w)).await);
        }
        comment(app, hosts[0], None, &w("spoiler")).await;
        comment(app, hosts[1], None, &w("harmless")).await;
        // Its comments are not searched, so nothing in one leaves it out.
        comment(app, hosts[3], None, &w("spoiler")).await;
        sqlx::query("UPDATE item SET comment_mode = 'hidden' WHERE id = $1")
            .bind(hosts[3])
            .execute(&app.db)
            .await
            .unwrap();
        let total = async |query: &str| {
            let query = told(query, &w);
            search_page(app, &visitor(), &[], &query, SearchSort::Relevance, (5, 0))
                .await
                .total
        };
        assert_eq!(total("{many}").await, 2104);
        assert_eq!(total("{many} -{spoiler}").await, 2102);
        assert_eq!(total("{few} -{spoiler}").await, 2);
        // And by either of two groups, each with its own.
        assert_eq!(total("{few} -{spoiler} or {spoiler} -{harmless}").await, 4);
        sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(&item_type)
            .execute(&app.db)
            .await
            .expect("the items go");
    });
}

/// A word typed again asks for nothing more, and as many as a search takes are all asked
/// for, of the item and its comments together.
#[test]
fn words_may_be_repeated_and_many() {
    run_test(async {
        let app = shared_app().await;
        let item_type = host_type(app, None).await;
        let w = own_words();
        let words: Vec<String> = (0..trovato_kernel::search::MAX_WORDS)
            .map(|n| w(&format!("word{n}x")))
            .collect();
        let whole = host_of(app, &item_type, "plain").await;
        comment(app, whole, None, &words.join(" ")).await;
        let split = host_of(app, &item_type, &words[..10].join(" ")).await;
        comment(app, split, None, &words[8..20].join(" ")).await;
        comment(app, split, None, &words[20..].join(" ")).await;
        let short = host_of(app, &item_type, &words[..10].join(" ")).await;
        comment(app, short, None, &words[11..].join(" ")).await;
        let mut both = vec![whole, split];
        both.sort_unstable();
        assert_eq!(found(app, &words.join(" ")).await, both);
        let again = vec![words[10].as_str(); 40].join(" ");
        assert_eq!(found(app, &again).await, both);
        let order = [words[10].as_str(), &again, "or", &again].join(" ");
        assert_eq!(found(app, &order).await, both);
    });
}

/// A comment with more words than an entry holds is stored, and found by those it begins
/// with.
#[test]
fn a_very_long_comment_is_found_by_its_beginning() {
    run_test(async {
        let app = shared_app().await;
        let item_type = host_type(app, None).await;
        let host = host_of(app, &item_type, "plain").await;
        let w = own_words();
        let id = comment(app, host, None, "short").await;
        sqlx::query(
            "UPDATE item SET fields = jsonb_build_object('body', jsonb_build_object('value', \
               $2 || ' ' || (SELECT string_agg(md5(n::text), ' ') FROM generate_series(1, 60000) n) \
               || ' ' || $3, 'format', 'plain_text')) WHERE id = $1",
        )
        .bind(id)
        .bind(w("first"))
        .bind(w("last"))
        .execute(&app.db)
        .await
        .expect("a very long comment");
        assert_eq!(found(app, &w("first")).await, [host]);
        assert_eq!(found(app, &w("last")).await, NOTHING);
    });
}

/// What the chat is given to answer `question` from.
async fn chat_reads(app: &TestApp, question: &str, min_rank: f32) -> String {
    let config = trovato_kernel::services::ai_chat::ChatConfig {
        rag_min_score: min_rank,
        ..Default::default()
    };
    app.state
        .ai_chat()
        .search_for_context(question, &config, &visitor(), app.state.items())
        .await
}

/// The chat reads an item that is found by its comments, whose rank is low whatever they
/// say: its lowest rank is of the words of an item, and one without them stays out.
#[test]
fn the_chat_reads_an_item_found_by_its_comments() {
    run_test(async {
        let app = shared_app().await;
        let item_type = host_type(app, None).await;
        let w = own_words();
        // The name, its words, a comment on it.
        for (name, more, said) in [
            ("apart", "", "{harbour} {lantern}"),
            ("between", "{harbour}", "{lantern}"),
            ("itself", "{harbour} {lantern}", "{harbour}"),
            ("alone", "{harbour} {lantern}", "nothing of it"),
            ("unsaid", "{harbour} {lantern}", "{harbour} {lantern}"),
        ] {
            let title = format!("{} {}", w(name), told(more, &w));
            let host = host_of(app, &item_type, &title).await;
            comment(app, host, None, &told(said, &w)).await;
            if name == "unsaid" {
                sqlx::query("UPDATE item SET comment_mode = 'hidden' WHERE id = $1")
                    .bind(host)
                    .execute(&app.db)
                    .await
                    .unwrap();
            }
        }
        let question = told("{harbour} {lantern}", &w);
        let usual = trovato_kernel::services::ai_chat::ChatConfig::default().rag_min_score;
        for (min_rank, read) in [
            (
                usual,
                &["apart", "between", "itself", "alone", "unsaid"][..],
            ),
            (1.0, &["apart", "between", "itself"][..]),
        ] {
            let context = chat_reads(app, &question, min_rank).await;
            for name in ["apart", "between", "itself", "alone", "unsaid"] {
                let is = context.contains(&w(name));
                assert_eq!(is, read.contains(&name), "{name}, {min_rank}: {context}");
            }
        }
    });
}

/// A long question to the chat is asked with the first words a search takes, those that
/// are too common to be indexed left out.
#[test]
fn a_long_question_to_the_chat_is_asked_with_its_first_words() {
    run_test(async {
        let app = shared_app().await;
        let item_type = host_type(app, None).await;
        let w = own_words();
        let most = trovato_kernel::search::MAX_WORDS;
        let words: Vec<String> = (0..most + 8).map(|n| w(&format!("word{n}x"))).collect();
        let host = host_of(app, &item_type, &w("plain")).await;
        comment(app, host, None, &words[..most].join(" ")).await;
        let question = format!("what is it with the {}", words.join(" and "));
        let context = chat_reads(app, &question, 0.1).await;
        assert!(context.contains(&w("plain")), "{context}");
        let missing = format!("{} {}", w("missing"), words.join(" "));
        assert_eq!(chat_reads(app, &missing, 0.1).await, "");
    });
}

/// A listing takes more words than one search does, and asks for all of them, of the item
/// and its comments.
#[test]
fn a_listing_is_searched_for_more_words_than_a_search_takes() {
    run_test(async {
        let app = shared_app().await;
        let item_type = host_type(app, None).await;
        let w = own_words();
        let most = trovato_kernel::search::MAX_WORDS;
        let words: Vec<String> = (0..2 * most + 5).map(|n| w(&format!("word{n}x"))).collect();
        let whole = host_of(app, &item_type, &words[..3].join(" ")).await;
        comment(app, whole, None, &words[3..40].join(" ")).await;
        comment(app, whole, None, &words[40..].join(" ")).await;
        let asked = json!({ "field": "search_vector", "operator": "full_text_search",
                            "value": null, "exposed": true });
        let listed = json!({ "base_table": "item", "kinds": ["content"], "filters": [asked] });
        let listing = gather(app, listed).await;
        let boss = administrator(app).await;
        let all = words.join("+");
        for (query, total) in [
            (all.clone(), 1),
            (format!("{all}+the+and+of"), 1),
            (format!("{all}+{}", w("missing")), 0),
            (format!("{}+{all}", w("missing")), 0),
        ] {
            let asked = format!("/api/v1/query/{listing}/execute?search_vector={query}");
            let listed: Value = serde_json::from_str(&page(app, &boss, &asked).await).unwrap();
            assert_eq!(listed["total"], json!(total), "{query}: {listed}");
        }
    });
}
