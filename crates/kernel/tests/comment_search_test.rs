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
