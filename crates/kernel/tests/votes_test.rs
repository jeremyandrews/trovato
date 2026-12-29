#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Votes (B294a): the store, the rules, REST, Gather, export and cleanup.
//!
//! Every test makes its own kinds (a random suffix on the name) and its own
//! users, items and comments, and removes them again: each test ends by
//! deleting its kinds and asserting that no vote, aggregate or reaction count
//! of them is left, and registers the same deletion as a deferred cleanup for
//! the run that fails first.
//!
//! Requires Postgres + Redis (the shared `TestApp`); runs in CI.

mod common;

use std::collections::HashMap;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{TestApp, extract_cookies, run_test, shared_app};
use serde_json::{Value, json};
use trovato_kernel::gather::{
    DisplayFormat, GatherQueryBuilder, PagerConfig, PagerStyle, QueryContext, QueryDefinition,
    QueryDisplay,
};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateComment, CreateItem};
use trovato_kernel::tap::UserContext;
use trovato_kernel::votes::VoteKind;
use trovato_kernel::votes::kinds;
use trovato_kernel::votes::service::{self, VoteError};
use trovato_kernel::votes::store::{self, Ballot};
use uuid::Uuid;

/// This process's own: another on the same database removes its type when its
/// tests end.
static ITEM_TYPE: std::sync::LazyLock<String> =
    std::sync::LazyLock::new(|| format!("votes_{}", &Uuid::now_v7().simple().to_string()[20..]));
const TYPE_SEED_LOCK: i64 = 0x_B294_0000_0001;

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

/// Tests running now that need the fixture item type; the last to finish removes it.
static TYPE_USERS: tokio::sync::Mutex<usize> = tokio::sync::Mutex::const_new(0);

async fn ensure_item_type(app: &TestApp) {
    app.ensure_plugin_enabled("trovato_comments").await;
    *TYPE_USERS.lock().await += 1;
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let mut users = TYPE_USERS.lock().await;
        *users -= 1;
        if *users == 0 {
            let _ = sqlx::query("DELETE FROM item_type WHERE type = $1")
                .bind(ITEM_TYPE.as_str())
                .execute(&pool)
                .await;
        }
    });
    let mut tx = app.db.begin().await.expect("begin");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TYPE_SEED_LOCK)
        .execute(&mut *tx)
        .await
        .expect("lock");
    let settings = json!({ "fields": [] });
    sqlx::query(
        "INSERT INTO item_type (type, label, description, has_title, title_label, plugin, settings) \
         VALUES ($1, 'Votes Test', 'Fixture', true, 'Title', 'core', $2) \
         ON CONFLICT (type) DO NOTHING",
    )
    .bind(ITEM_TYPE.as_str())
    .bind(&settings)
    .execute(&mut *tx)
    .await
    .expect("seed item type");
    tx.commit().await.expect("commit");
    app.state
        .content_types()
        .replace(&ITEM_TYPE, "Votes Test", Some("Fixture"), settings)
        .await
        .ok();
}

/// A kind named `<tag>_<random>`, saved, and deleted again at the end.
async fn make_kind(app: &TestApp, tag: &str, mut config: Value) -> Arc<VoteKind> {
    let name = format!("{tag}_{}", &Uuid::now_v7().simple().to_string()[20..]);
    config["name"] = json!(name);
    config["label"] = json!(tag);
    if config.get("item_types").is_none() {
        config["item_types"] = json!([*ITEM_TYPE]);
    }
    let kind: VoteKind = serde_json::from_value(config).expect("kind parses");
    let kind = kind.normalized().expect("kind is valid");
    kinds::save(&app.db, &kind).await.expect("save kind");
    let pool = app.db.clone();
    let cleanup_name = name.clone();
    common::defer_cleanup(move || async move {
        let _ = kinds::delete(&pool, &cleanup_name).await;
    });
    kinds::get(&name).expect("registered")
}

/// Delete `names` and prove nothing of them is left in any of the three tables.
async fn assert_no_leftovers(app: &TestApp, names: &[&str]) {
    for name in names {
        kinds::delete(&app.db, name).await.expect("delete kind");
    }
    let names: Vec<String> = names.iter().map(|n| (*n).to_string()).collect();
    for table in ["vote", "vote_aggregate", "vote_reaction_count"] {
        let sql = match table {
            "vote" => "SELECT count(*) FROM vote WHERE kind = ANY($1)",
            "vote_aggregate" => "SELECT count(*) FROM vote_aggregate WHERE kind = ANY($1)",
            _ => "SELECT count(*) FROM vote_reaction_count WHERE kind = ANY($1)",
        };
        let left: i64 = sqlx::query_scalar(sql)
            .bind(&names)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(left, 0, "{table} still holds rows of {names:?}");
    }
}

async fn new_user(app: &TestApp, label: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO users (id, name, pass, mail) VALUES ($1, $2, '', $3)")
        .bind(id)
        .bind(format!("{label}_{}", id.simple()))
        .bind(format!("{label}_{}@example.test", id.simple()))
        .execute(&app.db)
        .await
        .expect("create user");
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    id
}

async fn new_item(app: &TestApp, label: &str, author: Uuid, status: i16) -> Uuid {
    let id = app
        .state
        .items()
        .create(
            CreateItem {
                item_type: ITEM_TYPE.to_string(),
                title: format!("{label} {}", Uuid::now_v7().simple()),
                author_id: author,
                status: Some(status),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("votes test".to_string()),
            },
            &admin(),
        )
        .await
        .expect("create item")
        .id;
    let pool = app.db.clone();
    common::defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(id)
            .execute(&pool)
            .await;
    });
    id
}

fn as_admin(id: Uuid) -> UserContext {
    UserContext::administrator(id, vec!["administer site".to_string()])
}

fn voter(id: Uuid, kind: &VoteKind) -> UserContext {
    UserContext::authenticated(
        id,
        vec![
            "access content".to_string(),
            kind.vote_permission(),
            kind.results_permission(),
        ],
    )
}

async fn recount(app: &TestApp, kind: &str, target: Uuid) -> (i64, f64) {
    sqlx::query_as(
        "SELECT count(*), COALESCE(sum(value), 0)::float8 FROM vote \
         WHERE kind = $1 AND target_type = 'item' AND target_id = $2",
    )
    .bind(kind)
    .bind(target)
    .fetch_one(&app.db)
    .await
    .unwrap()
}

// -----------------------------------------------------------------------------
// The store
// -----------------------------------------------------------------------------

#[test]
fn fifty_tasks_casting_changing_and_retracting_keep_aggregates_equal_to_a_recount() {
    run_test(async {
        let app = shared_app().await;
        let stars = make_kind(app, "vt_conc", json!({"type": "stars"})).await;
        ensure_item_type(app).await;
        let react = make_kind(app, "vt_concr", json!({"type": "reaction"})).await;
        let author = new_user(app, "author").await;
        let target = new_item(app, "Conc", author, 1).await;

        // 50 users each cast, change, and every third retract; ten more tasks
        // share five users and flip the same vote back and forth.
        let mut shared = Vec::new();
        for _ in 0..5 {
            shared.push(new_user(app, "shared").await);
        }
        let mut fresh = Vec::new();
        for _ in 0..50 {
            fresh.push(new_user(app, "fresh").await);
        }
        let mut tasks = Vec::new();
        for i in 0..60usize {
            let (pool, stars, react) = (app.db.clone(), stars.clone(), react.clone());
            let user = if i < 50 { fresh[i] } else { shared[i % 5] };
            tasks.push(tokio::spawn(async move {
                let keys = ["like", "love", "laugh", "wow", "sad", "angry"];
                for round in 0..3usize {
                    let n = i + round;
                    let star = Ballot {
                        value: (n % 5 + 1) as f64,
                        reaction: None,
                    };
                    store::apply(&pool, &stars, "item", target, user, Some(star))
                        .await
                        .unwrap();
                    let r = Ballot {
                        value: 1.0,
                        reaction: Some(keys[n % 6].to_string()),
                    };
                    store::apply(&pool, &react, "item", target, user, Some(r))
                        .await
                        .unwrap();
                }
                if i % 3 == 0 {
                    store::apply(&pool, &stars, "item", target, user, None)
                        .await
                        .unwrap();
                    store::apply(&pool, &react, "item", target, user, None)
                        .await
                        .unwrap();
                }
            }));
        }
        for t in tasks {
            t.await.unwrap();
        }

        let (count, sum) = recount(app, &stars.name, target).await;
        assert!(count > 0);
        let tally = store::tally(&app.db, &stars.name, "item", target)
            .await
            .unwrap();
        let agg = tally.aggregate.expect("aggregate");
        assert_eq!(agg.count, count);
        assert_eq!(agg.sum, sum);
        assert_eq!(agg.average, sum / count as f64);
        let (c, m) = stars.prior();
        let want = (c * m + sum) / (c + count as f64);
        assert!(
            (agg.bayesian - want).abs() < 1e-9,
            "{} vs {want}",
            agg.bayesian
        );

        let rows: Vec<(String, i64)> = sqlx::query_as(
            "SELECT reaction, count(*) FROM vote WHERE kind = $1 AND target_id = $2 \
             GROUP BY reaction",
        )
        .bind(&react.name)
        .bind(target)
        .fetch_all(&app.db)
        .await
        .unwrap();
        let tally = store::tally(&app.db, &react.name, "item", target)
            .await
            .unwrap();
        assert_eq!(tally.reactions, rows.into_iter().collect());
        let total: i64 = tally.reactions.values().sum();
        assert_eq!(tally.aggregate.expect("aggregate").count, total);

        // The recount function the delete triggers use agrees with the live one.
        let before = store::tally(&app.db, &stars.name, "item", target)
            .await
            .unwrap();
        sqlx::query("SELECT vote_recompute($1, 'item', $2)")
            .bind(&stars.name)
            .bind(target)
            .execute(&app.db)
            .await
            .unwrap();
        let after = store::tally(&app.db, &stars.name, "item", target)
            .await
            .unwrap();
        let (b, a) = (before.aggregate.unwrap(), after.aggregate.unwrap());
        assert_eq!((b.count, b.sum), (a.count, a.sum));
        assert!((b.bayesian - a.bayesian).abs() < 1e-9);

        // Retracting every vote leaves no aggregate row at all.
        sqlx::query("SELECT vote_purge_user_votes(user_id) FROM (SELECT DISTINCT user_id FROM vote WHERE target_id = $1) u")
            .bind(target)
            .execute(&app.db)
            .await
            .unwrap();
        let tally = store::tally(&app.db, &stars.name, "item", target)
            .await
            .unwrap();
        assert!(tally.aggregate.is_none() && tally.reactions.is_empty());

        assert_no_leftovers(app, &[&stars.name, &react.name]).await;
    });
}

#[test]
fn a_changed_vote_moves_between_reactions_and_a_retract_removes_the_row() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let react = make_kind(app, "vt_move", json!({"type": "reaction"})).await;
        let user = new_user(app, "mover").await;
        let target = new_item(app, "Move", user, 1).await;
        let ballot = |k: &str| {
            Some(Ballot {
                value: 1.0,
                reaction: Some(k.into()),
            })
        };
        let o = store::apply(&app.db, &react, "item", target, user, ballot("like"))
            .await
            .unwrap();
        assert_eq!(o.tally.reactions.get("like"), Some(&1));
        let o = store::apply(&app.db, &react, "item", target, user, ballot("love"))
            .await
            .unwrap();
        assert_eq!(o.tally.reactions.get("like"), None);
        assert_eq!(o.tally.reactions.get("love"), Some(&1));
        assert_eq!(o.tally.aggregate.unwrap().count, 1);
        let o = store::apply(&app.db, &react, "item", target, user, None)
            .await
            .unwrap();
        assert!(o.tally.reactions.is_empty() && o.tally.aggregate.is_none());
        assert_no_leftovers(app, &[&react.name]).await;
    });
}

// -----------------------------------------------------------------------------
// The rules
// -----------------------------------------------------------------------------

#[test]
fn the_rules_refuse_what_they_should() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let kind = make_kind(app, "vt_rules", json!({"type": "stars"})).await;
        let author = new_user(app, "author").await;
        let fan = new_user(app, "fan").await;
        let item = new_item(app, "Rules", author, 1).await;
        let draft = new_item(app, "Draft", author, 0).await;
        let state = &app.state;

        // Anonymous voting is off.
        let anon = UserContext::anonymous();
        let r = service::cast(state, &anon, &kind.name, "item", item, Some(5.0), None).await;
        assert!(matches!(r, Err(VoteError::Anonymous)));

        // Without `vote <kind>`.
        let no_perm = UserContext::authenticated(fan, vec!["access content".into()]);
        let r = service::cast(state, &no_perm, &kind.name, "item", item, Some(5.0), None).await;
        assert!(matches!(r, Err(VoteError::Forbidden(_))), "{r:?}");

        // A translation is its item in other words: no target, as none is.
        let words = common::translate(&app.db, item, "it", "Regole", json!({})).await;
        let mut answers = Vec::new();
        for id in [words, Uuid::now_v7()] {
            let r = service::cast(
                state,
                &voter(fan, &kind),
                &kind.name,
                "item",
                id,
                Some(5.0),
                None,
            )
            .await;
            answers.push(format!("{:?}", r.expect_err("no such target")));
        }
        assert_eq!(answers[0], answers[1], "a translation");

        // The author cannot vote on their own item.
        let r = service::cast(
            state,
            &voter(author, &kind),
            &kind.name,
            "item",
            item,
            Some(5.0),
            None,
        )
        .await;
        assert!(matches!(r, Err(VoteError::Forbidden(_))), "{r:?}");

        // An item the voter may not view is not found.
        let r = service::cast(
            state,
            &voter(fan, &kind),
            &kind.name,
            "item",
            draft,
            Some(5.0),
            None,
        )
        .await;
        assert!(matches!(r, Err(VoteError::NotFound(_))), "{r:?}");

        // A kind that does not accept comments.
        let r = service::cast(
            state,
            &voter(fan, &kind),
            &kind.name,
            "comment",
            item,
            Some(5.0),
            None,
        )
        .await;
        assert!(matches!(r, Err(VoteError::NotFound(_))), "{r:?}");

        // Unknown kind, a bad ballot.
        let r = service::cast(
            state,
            &voter(fan, &kind),
            "nope",
            "item",
            item,
            Some(5.0),
            None,
        )
        .await;
        assert!(matches!(r, Err(VoteError::NotFound(_))));
        for bad in [0.0, 6.0, 2.5] {
            let r = service::cast(
                state,
                &voter(fan, &kind),
                &kind.name,
                "item",
                item,
                Some(bad),
                None,
            )
            .await;
            assert!(matches!(r, Err(VoteError::Invalid(_))), "{bad}: {r:?}");
        }

        // And the vote that is allowed, changed, then retracted.
        let me = voter(fan, &kind);
        let (_, o) = service::cast(state, &me, &kind.name, "item", item, Some(5.0), None)
            .await
            .unwrap();
        assert_eq!(o.tally.aggregate.as_ref().unwrap().count, 1);
        let (_, o) = service::cast(state, &me, &kind.name, "item", item, Some(2.0), None)
            .await
            .unwrap();
        assert_eq!(o.tally.aggregate.as_ref().unwrap().sum, 2.0);
        assert_eq!(o.previous.unwrap().value, 5.0);
        let (_, o) = service::retract(state, &me, &kind.name, "item", item)
            .await
            .unwrap();
        assert!(o.tally.aggregate.is_none());

        // Reading needs `view <kind> results`.
        let blind =
            UserContext::authenticated(fan, vec!["access content".into(), kind.vote_permission()]);
        let r = service::read(state, &blind, &kind.name, "item", item).await;
        assert!(matches!(r, Err(VoteError::Forbidden(_))));

        // A kind may let the author vote.
        let open = make_kind(
            app,
            "vt_open",
            json!({"type": "updown", "block_author": false}),
        )
        .await;
        let o = service::cast(
            state,
            &voter(author, &open),
            &open.name,
            "item",
            item,
            Some(1.0),
            None,
        )
        .await;
        assert!(o.is_ok(), "{o:?}");

        assert_no_leftovers(app, &[&kind.name, &open.name]).await;
    });
}

#[test]
fn comments_take_votes_only_as_their_item_may_be_viewed() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let kind = make_kind(
            app,
            "vt_cmt",
            json!({"type": "updown", "item_types": [], "comment_types": [*ITEM_TYPE]}),
        )
        .await;
        let author = new_user(app, "author").await;
        let commenter = new_user(app, "commenter").await;
        let fan = new_user(app, "fan").await;
        let item = new_item(app, "Thread", author, 1).await;
        let comment = app
            .state
            .comments()
            .create(
                CreateComment {
                    item_id: item,
                    parent_id: None,
                    author_id: commenter,
                    subject: None,
                    body: "hello".into(),
                    body_format: Some("plain_text".into()),
                    status: Some(1),
                },
                &admin(),
            )
            .await
            .expect("comment")
            .id;
        let state = &app.state;
        // The kind does not accept items.
        let r = service::cast(
            state,
            &voter(fan, &kind),
            &kind.name,
            "item",
            item,
            Some(1.0),
            None,
        )
        .await;
        assert!(matches!(r, Err(VoteError::Invalid(_))), "{r:?}");
        // The comment's author is blocked on their own comment; a fan is not.
        let r = service::cast(
            state,
            &voter(commenter, &kind),
            &kind.name,
            "comment",
            comment,
            Some(1.0),
            None,
        )
        .await;
        assert!(matches!(r, Err(VoteError::Forbidden(_))), "{r:?}");
        let o = service::cast(
            state,
            &voter(fan, &kind),
            &kind.name,
            "comment",
            comment,
            Some(-1.0),
            None,
        )
        .await;
        assert_eq!(o.unwrap().1.tally.aggregate.unwrap().sum, -1.0);
        // A viewer who cannot see the item cannot reach its comments' votes.
        let blind = UserContext::authenticated(fan, vec![kind.results_permission()]);
        let r = service::read(state, &blind, &kind.name, "comment", comment).await;
        assert!(matches!(r, Err(VoteError::NotFound(_))), "{r:?}");

        // Deleting the comment takes its votes and aggregate.
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(comment)
            .execute(&app.db)
            .await
            .unwrap();
        let tally = store::tally(&app.db, &kind.name, "comment", comment)
            .await
            .unwrap();
        assert!(tally.aggregate.is_none());
        assert_no_leftovers(app, &[&kind.name]).await;
    });
}

#[test]
fn the_rate_limit_stops_a_user_after_sixty_changes_a_minute() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let kind = make_kind(app, "vt_rate", json!({"type": "updown"})).await;
        let author = new_user(app, "author").await;
        let fan = new_user(app, "fan").await;
        let item = new_item(app, "Rate", author, 1).await;
        let me = voter(fan, &kind);
        let mut refused = None;
        for i in 0..70 {
            let v = if i % 2 == 0 { 1.0 } else { -1.0 };
            match service::cast(&app.state, &me, &kind.name, "item", item, Some(v), None).await {
                Ok(_) => {}
                Err(e) => {
                    refused = Some((i, e));
                    break;
                }
            }
        }
        let (at, err) = refused.expect("the limit applies");
        assert_eq!(at, 60);
        assert!(matches!(err, VoteError::RateLimited(_)));
        assert_no_leftovers(app, &[&kind.name]).await;
    });
}

// -----------------------------------------------------------------------------
// REST, and never another user's vote
// -----------------------------------------------------------------------------

async fn csrf(app: &TestApp, cookies: &str) -> (String, String) {
    let response = app
        .request_with_cookies(Request::get("/").body(Body::empty()).unwrap(), cookies)
        .await;
    let new_cookies = extract_cookies(&response);
    let cookies = if new_cookies.is_empty() {
        cookies.to_string()
    } else {
        new_cookies
    };
    let bytes = to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let html = String::from_utf8_lossy(&bytes).into_owned();
    let marker = "name=\"csrf-token\" content=\"";
    let start = html.find(marker).expect("csrf meta tag") + marker.len();
    (
        cookies,
        html[start..].split('"').next().unwrap().to_string(),
    )
}

async fn call(
    app: &TestApp,
    method: &str,
    path: &str,
    cookies: &str,
    token: Option<&mut String>,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let mut req = Request::builder().method(method).uri(path);
    if let Some(t) = token.as_deref() {
        req = req.header("X-CSRF-Token", t.as_str());
    }
    let body = match body {
        Some(b) => {
            req = req.header("content-type", "application/json");
            Body::from(b.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .request_with_cookies(req.body(body).unwrap(), cookies)
        .await;
    let status = response.status();
    // A spent token comes back replaced in a response header.
    if let (Some(t), Some(next)) = (token, response.headers().get("x-csrf-token")) {
        *t = next.to_str().unwrap().to_string();
    }
    let bytes = to_bytes(response.into_body(), 2 * 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[test]
fn rest_casts_reads_and_retracts_and_shows_no_one_else_s_vote() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let stars = make_kind(app, "vt_rest", json!({"type": "stars"})).await;
        let author = new_user(app, "author").await;
        let item = new_item(app, "Rest", author, 1).await;
        let perms = [
            "access content",
            stars.vote_permission().leak() as &str,
            stars.results_permission().leak() as &str,
        ];
        let (alice, alice_cookies) = common::user_holding(app, "vt-alice", &perms).await;
        let (bob, bob_cookies) = common::user_holding(app, "vt-bob", &perms).await;
        for id in [alice, bob] {
            let pool = app.db.clone();
            common::defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                    .bind(id)
                    .execute(&pool)
                    .await;
            });
        }
        let path = format!("/api/v1/votes/{}/item/{item}", stars.name);

        // No CSRF token: refused. Not signed in: 401.
        let (alice_cookies, mut token) = csrf(app, &alice_cookies).await;
        let (s, body) = call(
            app,
            "PUT",
            &path,
            &alice_cookies,
            None,
            Some(json!({"value": 5})),
        )
        .await;
        assert_eq!(s, StatusCode::FORBIDDEN, "{body}");
        let (s, _) = call(app, "PUT", &path, "", None, Some(json!({"value": 5}))).await;
        assert_eq!(s, StatusCode::UNAUTHORIZED);

        // Cast; a bad value is a 400.
        let (s, body) = call(
            app,
            "PUT",
            &path,
            &alice_cookies,
            Some(&mut token),
            Some(json!({"value": 5})),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(body["aggregate"]["count"], 1);
        assert_eq!(body["mine"]["value"], 5.0);
        let (s, _) = call(
            app,
            "PUT",
            &path,
            &alice_cookies,
            Some(&mut token),
            Some(json!({"value": 9})),
        )
        .await;
        assert_eq!(s, StatusCode::BAD_REQUEST);

        // Bob reads the aggregate and sees no vote of his, and nothing of Alice's.
        let (bob_cookies, mut bob_token) = csrf(app, &bob_cookies).await;
        let (s, body) = call(app, "GET", &path, &bob_cookies, None, None).await;
        assert_eq!(s, StatusCode::OK);
        assert_eq!(body["aggregate"]["count"], 1);
        assert!(body["mine"].is_null(), "{body}");
        assert!(!body.to_string().contains(&alice.to_string()), "{body}");

        // Bob votes; Alice changes hers; the aggregate follows.
        call(
            app,
            "PUT",
            &path,
            &bob_cookies,
            Some(&mut bob_token),
            Some(json!({"value": 3})),
        )
        .await;
        let (_, body) = call(
            app,
            "PUT",
            &path,
            &alice_cookies,
            Some(&mut token),
            Some(json!({"value": 1})),
        )
        .await;
        assert_eq!(body["aggregate"]["sum"], 4.0);
        assert_eq!(body["aggregate"]["count"], 2);

        // Alice's data export holds her vote and not Bob's.
        let response = app
            .request_with_cookies(
                Request::get("/user/data-export.json")
                    .body(Body::empty())
                    .unwrap(),
                &alice_cookies,
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK);
        let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        let doc: Value = serde_json::from_slice(&bytes).unwrap();
        let votes = doc["votes"].as_array().expect("votes in the export");
        let mine: Vec<_> = votes
            .iter()
            .filter(|v| v["kind"] == json!(stars.name))
            .collect();
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0]["value"], 1.0);

        // Retract.
        let (s, body) = call(app, "DELETE", &path, &alice_cookies, Some(&mut token), None).await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(body["aggregate"]["count"], 1);
        assert!(body["mine"].is_null());
        let _ = bob;
        assert_no_leftovers(app, &[&stars.name]).await;
    });
}

// -----------------------------------------------------------------------------
// Gather
// -----------------------------------------------------------------------------

fn def(json: Value) -> QueryDefinition {
    serde_json::from_value(json).expect("definition parses")
}

fn display() -> QueryDisplay {
    QueryDisplay {
        format: DisplayFormat::Table,
        items_per_page: Some(50),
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

/// An example shipped under `docs/examples/votes/`, as a definition JSON.
fn example(file: &str) -> Value {
    let path = common::project_root()
        .join("docs/examples/votes")
        .join(file);
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let yaml: Value = serde_yml::from_str(&text).expect("example parses");
    yaml["definition"].clone()
}

fn with_kind(mut definition: Value, kind: &str) -> Value {
    definition["relationships"][0]["conditions"][0]["value"] = json!(kind);
    definition
}

#[test]
fn the_example_gathers_compile_to_one_join_per_target() {
    kinds::register_gather_tables();
    let top = GatherQueryBuilder::new(
        def(with_kind(example("gather_query.top_rated.yml"), "rating")),
        LIVE_STAGE_ID,
    )
    .build(1, 11);
    println!("top rated:\n{top}\n");
    assert_eq!(
        top,
        "SELECT \"item\".*, COALESCE((SELECT \"_n\".\"value\" FROM \"item_aggregate\" AS \"_n\" WHERE \
         \"_n\".\"name\" = 'comments' AND \"_n\".\"key\" = CAST(\"item\".\"id\" AS text) AND \
         \"_n\".\"scope\" = 'public'), 0) AS \"comment_count\", \
         \"item\".\"id\" AS \"_access_id\", \"item\".\"type\" AS \"_access_type\", \
         \"item\".\"status\" AS \"_access_status\", \"item\".\"author_id\" AS \"_access_author_id\", \
         \"item\".\"stage_id\" AS \"_access_stage_id\", \"item\".\"kind\" AS \"_access_kind\" FROM \"item\" INNER JOIN \"vote_aggregate\" AS \"r\" ON \"item\".\"id\" = \"r\".\"target_id\" \
         AND \"r\".\"kind\" = 'rating' AND \"r\".\"target_type\" = 'item' \
         WHERE \"item\".\"status\" = '1' AND \"r\".\"count\" >= 3 \
         AND \"item\".\"stage_id\" = '0193a5a0-0000-7000-8000-000000000001' AND (item.kind = 0) AND \"item\".\"type\" = 'article' \
         ORDER BY \"r\".\"bayesian\" DESC, \"item\".\"id\" DESC LIMIT 11 OFFSET 0"
    );
    let most = GatherQueryBuilder::new(
        def(with_kind(
            example("gather_query.most_reacted.yml"),
            "reactions",
        )),
        LIVE_STAGE_ID,
    )
    .build(1, 11);
    println!("most reacted:\n{most}\n");
    assert_eq!(
        most,
        "SELECT \"item\".*, COALESCE((SELECT \"_n\".\"value\" FROM \"item_aggregate\" AS \"_n\" WHERE \
         \"_n\".\"name\" = 'comments' AND \"_n\".\"key\" = CAST(\"item\".\"id\" AS text) AND \
         \"_n\".\"scope\" = 'public'), 0) AS \"comment_count\", \
         \"item\".\"id\" AS \"_access_id\", \"item\".\"type\" AS \"_access_type\", \
         \"item\".\"status\" AS \"_access_status\", \"item\".\"author_id\" AS \"_access_author_id\", \
         \"item\".\"stage_id\" AS \"_access_stage_id\", \"item\".\"kind\" AS \"_access_kind\" FROM \"item\" INNER JOIN \"vote_aggregate\" AS \"r\" ON \"item\".\"id\" = \"r\".\"target_id\" \
         AND \"r\".\"kind\" = 'reactions' AND \"r\".\"target_type\" = 'item' \
         WHERE \"item\".\"status\" = '1' \
         AND \"item\".\"stage_id\" = '0193a5a0-0000-7000-8000-000000000001' AND (item.kind = 0) AND \"item\".\"type\" = 'article' \
         ORDER BY \"r\".\"count\" DESC, \"item\".\"id\" DESC LIMIT 11 OFFSET 0"
    );
}

fn rated_by_json(kind: &str, who: Uuid) -> Value {
    json!({
        "base_table": "item", "item_type": *ITEM_TYPE, "stage_aware": true,
        "filters": [{"field": "status", "operator": "equals", "value": 1}],
        "relationships": [{
            "name": "mine", "target_table": "vote", "mode": "exists",
            "local_field": "id", "foreign_field": "target_id",
            "conditions": [
                {"field": "kind", "operator": "equals", "value": kind},
                {"field": "target_type", "operator": "equals", "value": "item"},
                {"field": "user_id", "operator": "equals", "value": who.to_string()},
                {"field": "value", "operator": "equals", "value": 5}
            ]
        }],
        "sorts": [{"field": "created", "direction": "desc"}]
    })
}

#[test]
fn items_i_rated_five_is_one_scoped_exists() {
    kinds::register_gather_tables();
    let me = Uuid::parse_str("0193a5a0-0000-7000-8000-0000000000aa").unwrap();
    let sql = GatherQueryBuilder::new(def(rated_by_json("rating", me)), LIVE_STAGE_ID)
        .with_viewer(Some(UserContext::authenticated(me, vec![])))
        .build(1, 11);
    println!("rated five:\n{sql}\n");
    assert!(sql.contains("FROM \"vote\" AS \"mine\""), "{sql}");
    assert!(
        sql.contains("\"mine\".\"user_id\" = '0193a5a0-0000-7000-8000-0000000000aa' OR \"mine\".\"kind\" IN (SELECT \"name\" FROM \"vote_kind\" WHERE config->>'list_visibility' = 'public')"),
        "{sql}"
    );
}

async fn run_gather(
    app: &TestApp,
    definition: Value,
    viewer: UserContext,
    current: Option<Uuid>,
) -> Vec<Uuid> {
    let ctx = QueryContext {
        current_user_id: current,
        viewer: Some(viewer),
        url_args: HashMap::new(),
        language: None,
        ..Default::default()
    };
    let mut definition = definition;
    definition["item_type"] = json!(*ITEM_TYPE);
    let result = app
        .state
        .gather()
        .execute_definition(
            &def(definition),
            &display(),
            1,
            HashMap::new(),
            LIVE_STAGE_ID,
            &ctx,
        )
        .await
        .expect("gather executes");
    result
        .items
        .iter()
        .filter_map(|v| {
            v.get("id")
                .and_then(|t| t.as_str())
                .and_then(|s| s.parse().ok())
        })
        .collect()
}

#[test]
fn the_example_gathers_return_the_right_rows() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let stars = make_kind(app, "vt_top", json!({"type": "stars"})).await;
        let react = make_kind(app, "vt_hot", json!({"type": "reaction"})).await;
        let author = new_user(app, "author").await;
        let (best, good, lucky, bare) = (
            new_item(app, "Best", author, 1).await,
            new_item(app, "Good", author, 1).await,
            new_item(app, "Lucky", author, 1).await,
            new_item(app, "Bare", author, 1).await,
        );
        let cast = |kind: Arc<VoteKind>, item: Uuid, value: f64, reaction: Option<&str>| {
            let pool = app.db.clone();
            let reaction = reaction.map(str::to_string);
            async move {
                let user = new_user(app, "voter").await;
                let b = Ballot { value, reaction };
                store::apply(&pool, &kind, "item", item, user, Some(b))
                    .await
                    .unwrap();
            }
        };
        // best: 5 5 5 -> (15 + 15) / 8 = 3.75; good: 4 4 4 -> (15 + 12) / 8 = 3.375;
        // lucky: one 5, under the minimum count of three.
        for _ in 0..3 {
            cast(stars.clone(), best, 5.0, None).await;
            cast(stars.clone(), good, 4.0, None).await;
        }
        cast(stars.clone(), lucky, 5.0, None).await;
        // reactions: good 3, best 1, lucky 0.
        for k in ["like", "love", "wow"] {
            cast(react.clone(), good, 1.0, Some(k)).await;
        }
        cast(react.clone(), best, 1.0, Some("like")).await;

        let viewer = admin();
        let top = run_gather(
            app,
            with_kind(example("gather_query.top_rated.yml"), &stars.name),
            viewer.clone(),
            None,
        )
        .await;
        let ours = |rows: Vec<Uuid>| {
            rows.into_iter()
                .filter(|i| [best, good, lucky, bare].contains(i))
                .collect::<Vec<_>>()
        };
        assert_eq!(ours(top), vec![best, good]);
        let hot = run_gather(
            app,
            with_kind(example("gather_query.most_reacted.yml"), &react.name),
            viewer,
            None,
        )
        .await;
        assert_eq!(ours(hot), vec![good, best]);
        assert_no_leftovers(app, &[&stars.name, &react.name]).await;
    });
}

#[test]
fn a_gather_never_reads_another_user_s_vote_on_a_self_kind_and_does_on_a_public_one() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let private = make_kind(app, "vt_priv", json!({"type": "stars"})).await;
        let public = make_kind(
            app,
            "vt_pub",
            json!({"type": "stars", "list_visibility": "public"}),
        )
        .await;
        let author = new_user(app, "author").await;
        let (alice, bob) = (new_user(app, "alice").await, new_user(app, "bob").await);
        let item = new_item(app, "Scoped", author, 1).await;
        for kind in [&private, &public] {
            let b = Ballot {
                value: 5.0,
                reaction: None,
            };
            store::apply(&app.db, kind, "item", item, alice, Some(b))
                .await
                .unwrap();
        }
        let rows = |kind: &VoteKind, viewer: UserContext| {
            let definition = rated_by_json(&kind.name, alice);
            async move { run_gather(app, definition, viewer, None).await }
        };
        // Alice finds her own five on both kinds.
        assert!(rows(&private, as_admin(alice)).await.contains(&item));
        assert!(rows(&public, as_admin(alice)).await.contains(&item));
        // Bob, naming Alice's id in the definition, finds hers only where public.
        assert!(!rows(&private, as_admin(bob)).await.contains(&item));
        assert!(rows(&public, as_admin(bob)).await.contains(&item));
        // The anonymous viewer finds nothing on the self kind.
        assert!(
            !rows(&private, UserContext::anonymous())
                .await
                .contains(&item)
        );
        assert_no_leftovers(app, &[&private.name, &public.name]).await;
    });
}

// -----------------------------------------------------------------------------
// Cleanup and configuration
// -----------------------------------------------------------------------------

#[test]
fn deleting_a_target_or_a_user_removes_votes_and_recounts() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let kind = make_kind(app, "vt_gone", json!({"type": "stars"})).await;
        let author = new_user(app, "author").await;
        let (leaver, stayer) = (new_user(app, "leaver").await, new_user(app, "stayer").await);
        let (kept, doomed) = (
            new_item(app, "Kept", author, 1).await,
            new_item(app, "Doomed", author, 1).await,
        );
        for (user, value) in [(leaver, 1.0), (stayer, 5.0)] {
            for item in [kept, doomed] {
                let b = Ballot {
                    value,
                    reaction: None,
                };
                store::apply(&app.db, &kind, "item", item, user, Some(b))
                    .await
                    .unwrap();
            }
        }
        // A user who goes: their votes go, the aggregate is recounted from the rest.
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(leaver)
            .execute(&app.db)
            .await
            .unwrap();
        let agg = store::tally(&app.db, &kind.name, "item", kept)
            .await
            .unwrap()
            .aggregate
            .unwrap();
        assert_eq!((agg.count, agg.sum), (1, 5.0));
        let (c, m) = kind.prior();
        assert!((agg.bayesian - (c * m + 5.0) / (c + 1.0)).abs() < 1e-9);
        // An item that goes takes everything with it.
        sqlx::query("DELETE FROM item WHERE id = $1")
            .bind(doomed)
            .execute(&app.db)
            .await
            .unwrap();
        let t = store::tally(&app.db, &kind.name, "item", doomed)
            .await
            .unwrap();
        assert!(t.aggregate.is_none());
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM vote WHERE target_id = $1")
            .bind(doomed)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(left, 0);
        assert_no_leftovers(app, &[&kind.name]).await;
    });
}

#[test]
fn a_kind_travels_through_config_storage_with_its_defaults_and_permissions() {
    run_test(async {
        use trovato_kernel::config_storage::ConfigEntity;
        let app = shared_app().await;
        let name = format!("vt_cfg_{}", &Uuid::now_v7().simple().to_string()[20..]);
        let pool = app.db.clone();
        let n = name.clone();
        common::defer_cleanup(move || async move {
            let _ = kinds::delete(&pool, &n).await;
        });
        let kind: VoteKind = serde_json::from_value(json!({
            "name": name, "label": "Config", "type": "reaction", "item_types": [*ITEM_TYPE]
        }))
        .unwrap();
        app.config_storage()
            .save(&ConfigEntity::VoteKind(kind))
            .await
            .expect("saved");
        let Some(ConfigEntity::VoteKind(loaded)) =
            app.config_storage().load("vote_kind", &name).await.unwrap()
        else {
            panic!("kind did not load");
        };
        assert_eq!(loaded.reactions.len(), 6, "the default reaction set");
        assert_eq!(loaded.reactions[0].key, "like");
        assert!(loaded.block_author);
        assert!(
            kinds::permissions()
                .iter()
                .any(|(p, _)| *p == format!("vote {name}"))
        );
        assert!(
            kinds::permissions()
                .iter()
                .any(|(p, _)| *p == format!("view {name} results"))
        );

        // A bad kind is refused with every problem named.
        let bad: VoteKind = serde_json::from_value(json!({
            "name": "Bad Name", "label": "", "type": "stars"
        }))
        .unwrap();
        let err = app
            .config_storage()
            .save(&ConfigEntity::VoteKind(bad))
            .await
            .unwrap_err();
        let text = format!("{err:#}");
        assert!(
            text.contains("machine name")
                && text.contains("label")
                && text.contains("at least one"),
            "{text}"
        );

        // A kind with votes keeps its type.
        ensure_item_type(app).await;
        let user = new_user(app, "cfg").await;
        let target = new_item(app, "Cfg", user, 1).await;
        let ballot = Some(Ballot {
            value: 1.0,
            reaction: Some("like".into()),
        });
        let live = kinds::get(&name).unwrap();
        store::apply(&app.db, &live, "item", target, user, ballot)
            .await
            .unwrap();
        let mut changed = (*live).clone();
        changed.kind_type = trovato_kernel::votes::KindType::UpDown;
        changed.reactions.clear();
        let err = app
            .config_storage()
            .save(&ConfigEntity::VoteKind(changed))
            .await
            .unwrap_err();
        assert!(format!("{err:#}").contains("has votes"), "{err:#}");

        assert!(
            app.config_storage()
                .delete("vote_kind", &name)
                .await
                .unwrap()
        );
        assert_no_leftovers(app, &[&name]).await;
    });
}

#[test]
fn changing_the_prior_moves_every_stored_bayesian_average() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let kind = make_kind(app, "vt_prior", json!({"type": "stars"})).await;
        let user = new_user(app, "prior").await;
        let target = new_item(app, "Prior", user, 1).await;
        let b = Ballot {
            value: 5.0,
            reaction: None,
        };
        store::apply(&app.db, &kind, "item", target, user, Some(b))
            .await
            .unwrap();
        let mut heavier = (*kind).clone();
        heavier.prior_weight = Some(10.0);
        heavier.prior_mean = Some(2.0);
        kinds::save(&app.db, &heavier).await.unwrap();
        let agg = store::tally(&app.db, &kind.name, "item", target)
            .await
            .unwrap()
            .aggregate
            .unwrap();
        // (10 * 2 + 5) / (10 + 1)
        assert!(
            (agg.bayesian - 25.0 / 11.0).abs() < 1e-9,
            "{}",
            agg.bayesian
        );
        assert_no_leftovers(app, &[&kind.name]).await;
    });
}

// -----------------------------------------------------------------------------
// Regressions: what a write discloses, parents that go, saves, retries
// -----------------------------------------------------------------------------

#[test]
fn a_write_shows_the_totals_only_to_a_caller_who_may_read_the_results() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let stars = make_kind(app, "vt_disc", json!({"type": "stars"})).await;
        let author = new_user(app, "author").await;
        let item = new_item(app, "Disclosure", author, 1).await;
        let path = format!("/api/v1/votes/{}/item/{item}", stars.name);
        // Someone else's vote makes a tally to protect.
        let other = new_user(app, "other").await;
        store::apply(
            &app.db,
            &stars,
            "item",
            item,
            other,
            Some(Ballot {
                value: 4.0,
                reaction: None,
            }),
        )
        .await
        .unwrap();

        let vote_only = ["access content", stars.vote_permission().leak() as &str];
        let (caster, cookies) = common::user_holding(app, "vt-voter", &vote_only).await;
        let viewer_only = ["access content"];
        let (watcher, watcher_cookies) = common::user_holding(app, "vt-watch", &viewer_only).await;
        for id in [caster, watcher] {
            let pool = app.db.clone();
            common::defer_cleanup(move || async move {
                let _ = sqlx::query("DELETE FROM users WHERE id = $1")
                    .bind(id)
                    .execute(&pool)
                    .await;
            });
        }
        // PUT by a caller without `view <kind> results`: their ballot, no tally.
        let (cookies, mut token) = csrf(app, &cookies).await;
        let (s, body) = call(
            app,
            "PUT",
            &path,
            &cookies,
            Some(&mut token),
            Some(json!({"value": 5})),
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert_eq!(body["mine"]["value"], 5.0, "{body}");
        assert!(body["aggregate"].is_null(), "{body}");
        // DELETE by a viewer who never voted: no tally either.
        let (watcher_cookies, mut watcher_token) = csrf(app, &watcher_cookies).await;
        let (s, body) = call(
            app,
            "DELETE",
            &path,
            &watcher_cookies,
            Some(&mut watcher_token),
            None,
        )
        .await;
        assert_eq!(s, StatusCode::OK, "{body}");
        assert!(
            body["aggregate"].is_null() && body["mine"].is_null(),
            "{body}"
        );
        assert_no_leftovers(app, &[&stars.name]).await;
    });
}

#[test]
fn a_vote_for_a_deleted_target_user_or_kind_is_refused_and_leaves_nothing() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let kind = make_kind(app, "vt_orphan", json!({"type": "stars"})).await;
        let author = new_user(app, "author").await;
        let user = new_user(app, "orphan").await;
        let item = new_item(app, "Orphan", author, 1).await;
        let b = || {
            Some(Ballot {
                value: 3.0,
                reaction: None,
            })
        };
        // A target that does not exist, and a user that does not.
        let r = store::apply(&app.db, &kind, "item", Uuid::now_v7(), user, b()).await;
        assert!(r.is_err());
        let r = store::apply(&app.db, &kind, "item", item, Uuid::now_v7(), b()).await;
        assert!(r.is_err());
        // A kind deleted after the caller loaded it.
        let stale = (*kind).clone();
        kinds::delete(&app.db, &kind.name).await.unwrap();
        let r = store::apply(&app.db, &stale, "item", item, user, b()).await;
        assert!(r.is_err());
        assert_no_leftovers(app, &[&kind.name]).await;
    });
}

#[test]
fn a_stale_kind_snapshot_still_scores_with_the_stored_prior() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let kind = make_kind(app, "vt_stale", json!({"type": "stars"})).await;
        let author = new_user(app, "author").await;
        let user = new_user(app, "voter").await;
        let item = new_item(app, "Stale", author, 1).await;
        let mut heavier = (*kind).clone();
        heavier.prior_weight = Some(10.0);
        heavier.prior_mean = Some(2.0);
        kinds::save(&app.db, &heavier).await.unwrap();
        // `kind` is the snapshot from before the save.
        let b = Ballot {
            value: 5.0,
            reaction: None,
        };
        let o = store::apply(&app.db, &kind, "item", item, user, Some(b))
            .await
            .unwrap();
        let agg = o.tally.aggregate.unwrap();
        assert!(
            (agg.bayesian - 25.0 / 11.0).abs() < 1e-9,
            "{}",
            agg.bayesian
        );
        assert_no_leftovers(app, &[&kind.name]).await;
    });
}

#[test]
fn a_reaction_in_use_cannot_be_dropped_and_a_label_edit_rewrites_nothing() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let kind = make_kind(app, "vt_keys", json!({"type": "reaction"})).await;
        let author = new_user(app, "author").await;
        let user = new_user(app, "voter").await;
        let item = new_item(app, "Keys", author, 1).await;
        let b = Ballot {
            value: 1.0,
            reaction: Some("sad".into()),
        };
        store::apply(&app.db, &kind, "item", item, user, Some(b))
            .await
            .unwrap();
        let mut fewer = (*kind).clone();
        fewer.reactions.retain(|r| r.key != "sad");
        let err = kinds::save(&app.db, &fewer).await.unwrap_err();
        assert!(format!("{err:#}").contains("reaction 'sad'"), "{err:#}");
        // A key nobody used can go; a label edit touches no aggregate row.
        let mut relabelled = (*kind).clone();
        relabelled.reactions.retain(|r| r.key != "angry");
        relabelled.label = "Renamed".into();
        let xmin = |app: &TestApp| {
            let pool = app.db.clone();
            let name = kind.name.clone();
            async move {
                sqlx::query_scalar::<_, String>(
                    "SELECT xmin::text FROM vote_aggregate WHERE kind = $1",
                )
                .bind(name)
                .fetch_one(&pool)
                .await
                .unwrap()
            }
        };
        let before = xmin(app).await;
        kinds::save(&app.db, &relabelled).await.unwrap();
        assert_eq!(before, xmin(app).await, "the aggregate row was rewritten");
        assert_no_leftovers(app, &[&kind.name]).await;
    });
}

#[test]
fn casting_what_was_already_cast_changes_nothing() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let kind = make_kind(app, "vt_same", json!({"type": "stars"})).await;
        let author = new_user(app, "author").await;
        let fan = new_user(app, "fan").await;
        let item = new_item(app, "Same", author, 1).await;
        let me = voter(fan, &kind);
        let (_, first) = service::cast(&app.state, &me, &kind.name, "item", item, Some(4.0), None)
            .await
            .unwrap();
        let (_, again) = service::cast(&app.state, &me, &kind.name, "item", item, Some(4.0), None)
            .await
            .unwrap();
        // The retry reports the vote it found, so no change is announced.
        assert_eq!(again.previous, again.current);
        assert!(first.previous.is_none());
        assert_eq!(again.tally.aggregate.unwrap().count, 1);
        assert_no_leftovers(app, &[&kind.name]).await;
    });
}

#[test]
fn a_user_who_leaves_after_voting_on_shared_targets_does_not_deadlock_with_voters() {
    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let kind = make_kind(app, "vt_lock", json!({"type": "stars"})).await;
        let author = new_user(app, "author").await;
        let items = [
            new_item(app, "Lock A", author, 1).await,
            new_item(app, "Lock B", author, 1).await,
            new_item(app, "Lock C", author, 1).await,
        ];
        let leavers = [new_user(app, "leaver").await, new_user(app, "leaver").await];
        let stayer = new_user(app, "stayer").await;
        for user in leavers.iter().chain([&stayer]) {
            for item in items {
                let b = Ballot {
                    value: 2.0,
                    reaction: None,
                };
                store::apply(&app.db, &kind, "item", item, *user, Some(b))
                    .await
                    .unwrap();
            }
        }
        // Both accounts go at once while the stayer keeps changing a vote.
        let mut tasks = Vec::new();
        for user in leavers {
            let pool = app.db.clone();
            tasks.push(tokio::spawn(async move {
                sqlx::query("DELETE FROM users WHERE id = $1")
                    .bind(user)
                    .execute(&pool)
                    .await
                    .unwrap();
            }));
        }
        let (pool, kind2) = (app.db.clone(), kind.clone());
        tasks.push(tokio::spawn(async move {
            for round in 0..10 {
                for item in items {
                    let b = Ballot {
                        value: f64::from(round % 5 + 1),
                        reaction: None,
                    };
                    store::apply(&pool, &kind2, "item", item, stayer, Some(b))
                        .await
                        .unwrap();
                }
            }
        }));
        for t in tasks {
            tokio::time::timeout(std::time::Duration::from_secs(60), t)
                .await
                .expect("no deadlock")
                .unwrap();
        }
        for item in items {
            let (count, sum) = recount(app, &kind.name, item).await;
            let agg = store::tally(&app.db, &kind.name, "item", item)
                .await
                .unwrap()
                .aggregate
                .unwrap();
            assert_eq!((agg.count, agg.sum), (count, sum));
            assert_eq!(count, 1);
        }
        assert_no_leftovers(app, &[&kind.name]).await;
    });
}

/// A plugin's vote is the acting user's own and is decided as the REST routes
/// decide it: the same answer, the same refusals, each with its code.
#[test]
fn a_plugin_casts_and_retracts_the_acting_user_s_vote_by_the_same_rules() {
    use trovato_kernel::host::vote::vote_for;
    use trovato_sdk::host_errors as codes;

    run_test(async {
        let app = shared_app().await;
        ensure_item_type(app).await;
        let kind = make_kind(
            app,
            "vt_plugin",
            json!({"type": "updown", "item_types": [], "comment_types": [*ITEM_TYPE]}),
        )
        .await;
        let author = new_user(app, "author").await;
        let commenter = new_user(app, "commenter").await;
        let fan = new_user(app, "fan").await;
        let item = new_item(app, "Thread", author, 1).await;
        let comment = app
            .state
            .comments()
            .create(
                CreateComment {
                    item_id: item,
                    parent_id: None,
                    author_id: commenter,
                    subject: None,
                    body: "hello".into(),
                    body_format: Some("plain_text".into()),
                    status: Some(1),
                },
                &admin(),
            )
            .await
            .expect("comment")
            .id;
        let services = app.state.tap_services();
        let on = |value: f64| json!({"kind": kind.name, "target_type": "comment", "target_id": comment, "value": value});
        let vote = |user: UserContext, body: Value, cast: bool| async move {
            vote_for(services, "some_plugin", &user, &body.to_string(), cast)
                .await
                .map(|s| serde_json::from_str::<Value>(&s).unwrap())
        };

        // Without `view <kind> results`: the voter's own ballot, no totals.
        let quiet =
            UserContext::authenticated(fan, vec!["access content".into(), kind.vote_permission()]);
        let answer = vote(quiet, on(1.0), true).await.unwrap();
        assert_eq!(answer["mine"]["value"], 1.0, "{answer}");
        assert!(answer["aggregate"].is_null(), "{answer}");
        // With it, both; and a second vote replaces the first.
        let reader = voter(fan, &kind);
        let answer = vote(reader.clone(), on(-1.0), true).await.unwrap();
        assert_eq!(answer["aggregate"]["count"], 1, "{answer}");
        assert_eq!(answer["aggregate"]["sum"], -1.0, "{answer}");

        // Refused.
        let no_permission = UserContext::authenticated(fan, vec!["access content".into()]);
        let blind = UserContext::authenticated(fan, vec![kind.vote_permission()]);
        let mut missing = on(1.0);
        missing["target_id"] = json!(Uuid::now_v7());
        let mut on_item = on(1.0);
        on_item["target_type"] = json!("item");
        on_item["target_id"] = json!(item);
        let mut no_kind = on(1.0);
        no_kind["kind"] = json!("no_such_kind");
        let mut for_another = on(1.0);
        for_another["user_id"] = json!(author);
        for (user, body, code) in [
            (UserContext::anonymous(), on(1.0), codes::ERR_VOTE_DENIED),
            (no_permission, on(1.0), codes::ERR_VOTE_DENIED),
            // Their own comment.
            (voter(commenter, &kind), on(1.0), codes::ERR_VOTE_DENIED),
            // Cron and the queue act for no person.
            (
                UserContext::system(fan, vec![kind.vote_permission()]),
                on(1.0),
                codes::ERR_VOTE_DENIED,
            ),
            // May not view the item the comment is on.
            (blind, on(1.0), codes::ERR_VOTE_NOT_FOUND),
            (voter(fan, &kind), missing, codes::ERR_VOTE_NOT_FOUND),
            (voter(fan, &kind), no_kind, codes::ERR_VOTE_NOT_FOUND),
            (voter(fan, &kind), on(3.0), codes::ERR_VOTE_INVALID),
            (voter(fan, &kind), on_item, codes::ERR_VOTE_INVALID),
            // No call names another voter.
            (voter(fan, &kind), for_another, codes::ERR_PARAM_DESERIALIZE),
        ] {
            let got = vote(user, body.clone(), true).await;
            assert_eq!(got, Err(code), "{body}");
        }
        // A `tap_vote` handler that voted would hear of its own vote.
        let nested = service::telling_for_test(vote(voter(fan, &kind), on(1.0), true)).await;
        assert_eq!(nested, Err(codes::ERR_VOTE_DENIED));
        let tally = store::tally(&app.db, &kind.name, "comment", comment)
            .await
            .unwrap();
        assert_eq!(tally.aggregate.unwrap().sum, -1.0, "none of them counted");

        // Retracting leaves nothing, and asks for no ballot.
        let mut gone = on(1.0);
        gone.as_object_mut().unwrap().remove("value");
        let answer = vote(reader, gone, false).await.unwrap();
        assert!(
            answer["mine"].is_null() && answer["aggregate"].is_null(),
            "{answer}"
        );
        assert_no_leftovers(app, &[&kind.name]).await;
    });
}
