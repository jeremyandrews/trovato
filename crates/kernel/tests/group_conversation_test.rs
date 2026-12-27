#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Direct messages as private groups (B298d): a conversation of 2 to 50
//! members, built from the shipped config (`group::conversation`).
//!
//! - members see every message, in order, on item pages, in the thread
//!   gather, in search and in REST; an outsider, a removed member and the
//!   anonymous visitor see none of it, nor the conversation in an inbox;
//! - the 51st member is refused;
//! - posting a message moves `group_stats.last_activity` and the content
//!   count, and never re-saves the group item;
//! - the inbox and the thread gathers compile to the SQL the benchmark
//!   measures.
//!
//! Requires Postgres + Redis (the shared `TestApp`) for all but the SQL tests.

mod common;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{defer_cleanup, run_test, shared_app};
use trovato_kernel::gather::{
    DisplayFormat, GatherQueryBuilder, PagerConfig, PagerStyle, QueryContext, QueryDefinition,
    QueryDisplay,
};
use trovato_kernel::group::conversation::{
    self, MAX_MEMBERS, group_type, inbox_query, message_fields, thread_query,
};
use trovato_kernel::group::{GroupError, GroupService};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{Item, ItemType, User};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const PERMS: [&str; 3] = ["access content", "search content", "publish content"];

/// Everything one test made, removed by `cleanup`.
#[derive(Clone)]
struct Fixture {
    db: sqlx::PgPool,
    groups: Arc<GroupService>,
    marker: String,
    conversation: String,
    message: String,
    users: Arc<Mutex<Vec<Uuid>>>,
}

/// A user the test signs in as: id, cookies and the context a request carries.
struct Person {
    id: Uuid,
    cookies: String,
    ctx: UserContext,
}

impl Fixture {
    async fn new(app: &'static common::TestApp, tag: &str) -> Self {
        let sfx = Uuid::now_v7().simple().to_string();
        let sfx = sfx[sfx.len() - 10..].to_string();
        let fixture = Self {
            db: app.db.clone(),
            groups: app.state.groups().clone(),
            marker: format!("B298d{tag}{sfx}"),
            conversation: format!("b298d{tag}c{sfx}"),
            message: format!("b298d{tag}m{sfx}"),
            users: Arc::default(),
        };
        let deferred = fixture.clone();
        defer_cleanup(move || async move { deferred.cleanup().await });
        app.state
            .content_types()
            .create(&fixture.message, "B298d message", None, message_fields())
            .await
            .expect("create message type");
        fixture
            .groups
            .save_type(&group_type(&fixture.conversation, &fixture.message))
            .await
            .expect("save conversation type");
        fixture
    }

    /// A signed in user holding `PERMS`.
    async fn person(&self, app: &common::TestApp) -> Person {
        let (id, cookies) = common::user_holding(app, "b298d", &PERMS).await;
        self.users.lock().unwrap().push(id);
        Person {
            id,
            cookies,
            ctx: context_of(app, id).await,
        }
    }

    /// `n` more users with no session, who hold `PERMS` through the site's
    /// authenticated role like everyone else.
    async fn bare_users(&self, n: usize) -> Vec<Uuid> {
        let ids: Vec<Uuid> = (0..n).map(|_| Uuid::now_v7()).collect();
        for id in &ids {
            // Recorded first, so a failure part way still cleans up (the
            // delete of an id never inserted is a no-op).
            self.users.lock().unwrap().push(*id);
            sqlx::query(
                "INSERT INTO users (id, name, pass, mail, status) \
                 VALUES ($1, $2, 'x', $3, 1)",
            )
            .bind(id)
            .bind(format!("b298d_{}", id.simple()))
            .bind(format!("{}@example.com", id.simple()))
            .execute(&self.db)
            .await
            .expect("insert user");
        }
        ids
    }

    async fn conversation_of(&self, creator: &Person, title: &str) -> Uuid {
        self.groups
            .create_group(
                &self.conversation,
                &format!("{} {title}", self.marker),
                1,
                &UserContext::administrator(creator.id, vec![]),
            )
            .await
            .expect("create conversation")
            .id
    }

    /// The search word of message `n`, unique to this fixture so tests running
    /// side by side never find each other's messages.
    fn word(&self, n: usize) -> String {
        format!("zq{n}{}", self.marker.to_lowercase())
    }

    /// `poster` writes message number `n` in `group`.
    async fn post(&self, group: Uuid, poster: &Person, n: usize) -> Uuid {
        self.groups
            .create_content_as(
                group,
                &self.message,
                &format!("{} msg {n} {}", self.marker, self.word(n)),
                serde_json::json!({"body": {"value": format!("hello {n}"), "format": "plain_text"}}),
                1,
                &poster.ctx,
            )
            .await
            .expect("post message")
            .id
    }

    async fn cleanup(&self) {
        let like = format!("%{}%", self.marker);
        let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE title LIKE $1")
            .bind(&like)
            .fetch_all(&self.db)
            .await
            .unwrap_or_default();
        let _ = self.groups.delete_type(&self.conversation).await;
        sqlx::query("DELETE FROM item WHERE id = ANY($1)")
            .bind(&ids)
            .execute(&self.db)
            .await
            .ok();
        for t in [&self.conversation, &self.message] {
            let _ = ItemType::delete(&self.db, t).await;
        }
        let users: Vec<Uuid> = self.users.lock().unwrap().clone();
        sqlx::query("DELETE FROM users WHERE id = ANY($1)")
            .bind(&users)
            .execute(&self.db)
            .await
            .ok();
        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM item WHERE title LIKE $1) \
             + (SELECT COUNT(*) FROM group_type WHERE machine_name = $2) \
             + (SELECT COUNT(*) FROM item_type WHERE type = $2 OR type = $3) \
             + (SELECT COUNT(*) FROM group_relationship WHERE target_id = ANY($4)) \
             + (SELECT COUNT(*) FROM users WHERE id = ANY($4))",
        )
        .bind(&like)
        .bind(&self.conversation)
        .bind(&self.message)
        .bind(&users)
        .fetch_one(&self.db)
        .await
        .unwrap_or(-1);
        assert_eq!(left, 0, "the test left rows behind");
    }
}

async fn context_of(app: &common::TestApp, id: Uuid) -> UserContext {
    let user = User::find_by_id(&app.db, id)
        .await
        .expect("load user")
        .expect("user exists");
    trovato_kernel::routes::helpers::user_context_for(&app.state, &user).await
}

async fn get(
    app: &common::TestApp,
    path: &str,
    cookies: &str,
    bucket: &str,
) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::get(path)
                .header("x-forwarded-for", common::test_ip_for(bucket))
                .body(Body::empty())
                .expect("build request"),
            cookies,
        )
        .await;
    let status = response.status();
    let body = to_bytes(response.into_body(), 64 * 1024 * 1024)
        .await
        .expect("read body");
    (status, String::from_utf8_lossy(&body).into_owned())
}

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

/// The ids a real Gather returns for `definition` as `viewer`, in order.
async fn gather(
    app: &common::TestApp,
    viewer: &UserContext,
    definition: serde_json::Value,
    url_args: &[(&str, String)],
    per_page: u32,
) -> Vec<Uuid> {
    let definition: QueryDefinition = serde_json::from_value(definition).expect("definition");
    let ctx = QueryContext {
        current_user_id: viewer.authenticated.then_some(viewer.id),
        viewer: Some(viewer.clone()),
        url_args: url_args
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect::<HashMap<_, _>>(),
        ..Default::default()
    };
    app.state
        .gather()
        .execute_definition(
            &definition,
            &display(per_page),
            1,
            HashMap::new(),
            LIVE_STAGE_ID,
            &ctx,
        )
        .await
        .expect("gather executes")
        .items
        .iter()
        .filter_map(|v| v.get("id").and_then(|i| i.as_str()))
        .map(|s| Uuid::parse_str(s).unwrap())
        .collect()
}

/// What a search for `word` finds as `who`: through the service and through
/// REST, which must agree.
async fn search_ids(
    app: &common::TestApp,
    who: &UserContext,
    cookies: &str,
    word: &str,
) -> Vec<Uuid> {
    let visibility = app
        .state
        .items()
        .search_visibility(who, &[LIVE_STAGE_ID])
        .await;
    let found = app
        .state
        .search()
        .search_unrecorded(word, &visibility, 50, 0)
        .await
        .expect("search runs");
    let service: Vec<Uuid> = found.results.iter().map(|r| r.id).collect();
    let (status, body) = get(
        app,
        &format!("/api/v1/search?q={word}"),
        cookies,
        "b298d-search",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "search api: {body}");
    let v: serde_json::Value = serde_json::from_str(&body).expect("search json");
    let mut rest: Vec<Uuid> = v["data"]
        .as_array()
        .expect("data")
        .iter()
        .filter_map(|e| e["id"].as_str())
        .map(|s| Uuid::parse_str(s).unwrap())
        .collect();
    let mut sorted = service.clone();
    sorted.sort();
    rest.sort();
    assert_eq!(rest, sorted, "search and its REST route agree");
    service
}

/// Every route that could show `messages` to `who` shows none of them.
async fn sees_nothing(
    app: &'static common::TestApp,
    fx: &Fixture,
    who: &str,
    ctx: &UserContext,
    cookies: &str,
    group: Uuid,
    messages: &[Uuid],
) {
    let bucket = format!("b298d-{who}");
    for id in std::iter::once(&group).chain(messages.iter()) {
        let (status, _) = get(app, &format!("/item/{id}"), cookies, &bucket).await;
        assert!(
            matches!(
                status,
                StatusCode::NOT_FOUND
                    | StatusCode::FORBIDDEN
                    | StatusCode::UNAUTHORIZED
                    | StatusCode::SEE_OTHER
            ),
            "{who} must be denied /item/{id}, got {status}"
        );
    }
    let thread = gather(
        app,
        ctx,
        thread_query(&fx.message),
        &[("conversation", group.to_string())],
        50,
    )
    .await;
    assert!(thread.is_empty(), "{who} reads the thread: {thread:?}");
    let inbox = gather(app, ctx, inbox_query(&fx.conversation), &[], 20).await;
    assert!(!inbox.contains(&group), "{who} has it in an inbox");
    let (status, body) = get(
        app,
        &format!("/api/v1/items?type={}&per_page=100", fx.message),
        cookies,
        &bucket,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{who} rest list: {body}");
    for id in messages {
        assert!(
            !body.contains(&id.to_string()),
            "{who} lists message {id} over REST"
        );
    }
    // Every message carries its own search word, zq1 onward.
    for n in 1..=messages.len() {
        let found = search_ids(app, ctx, cookies, &fx.word(n)).await;
        assert!(
            found
                .iter()
                .all(|id| !messages.contains(id) && *id != group),
            "{who} finds message {n} by search"
        );
    }
}

/// A conversation of `members` people with `messages` messages: everything a
/// member may do works, and nobody else sees any of it.
async fn exercise(app: &'static common::TestApp, tag: &str, members: usize, messages: usize) {
    let fx = Fixture::new(app, tag).await;
    let outsider = fx.person(app).await;
    let removed = fx.person(app).await;
    let creator = fx.person(app).await;
    let second = fx.person(app).await;
    let group = fx.conversation_of(&creator, "thread").await;

    // The creator is a member; the second member is added by a member, as the
    // type says members may; the removed-to-be is added too.
    fx.groups
        .add_as(group, second.id, &[], &creator.ctx)
        .await
        .expect("a member adds a member");
    let mut count = 2;
    if members > 2 {
        fx.groups
            .add_as(group, removed.id, &[], &second.ctx)
            .await
            .expect("another member adds one");
        count += 1;
        for id in fx.bare_users(members - count).await {
            fx.groups
                .add_as(group, id, &[], &creator.ctx)
                .await
                .expect("add a member");
            count += 1;
        }
    }
    assert_eq!(count, members.max(2));
    assert_eq!(
        fx.groups.stats(group).await.unwrap().unwrap().member_count,
        members.max(2) as i32
    );

    // Messages, alternating authors.
    let mut posted = Vec::new();
    for n in 0..messages {
        let who = if n % 2 == 0 { &creator } else { &second };
        posted.push(fx.post(group, who, n + 1).await);
    }

    // A member sees every message, in order, in every surface.
    let newest_first: Vec<Uuid> = posted.iter().rev().copied().collect();
    for who in [&creator, &second] {
        let thread = gather(
            app,
            &who.ctx,
            thread_query(&fx.message),
            &[("conversation", group.to_string())],
            50,
        )
        .await;
        assert_eq!(thread, newest_first, "the thread, newest first");
        for id in std::iter::once(&group).chain(posted.iter()) {
            let (status, _) = get(app, &format!("/item/{id}"), &who.cookies, "b298d-member").await;
            assert_eq!(status, StatusCode::OK, "a member sees /item/{id}");
        }
        let inbox = gather(app, &who.ctx, inbox_query(&fx.conversation), &[], 20).await;
        assert_eq!(inbox, vec![group], "the inbox lists the conversation");
        let (status, body) = get(
            app,
            &format!("/api/v1/items?type={}&per_page=100", fx.message),
            &who.cookies,
            "b298d-member",
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        for id in &posted {
            assert!(
                body.contains(&id.to_string()),
                "REST lists {id} to a member"
            );
        }
    }
    let found = search_ids(app, &creator.ctx, &creator.cookies, &fx.word(1)).await;
    assert!(
        found.contains(&posted[0]),
        "a member finds a message by search"
    );

    // Outsider and anonymous see nothing.
    sees_nothing(
        app,
        &fx,
        "outsider",
        &outsider.ctx,
        &outsider.cookies,
        group,
        &posted,
    )
    .await;
    let mut anonymous = UserContext::anonymous();
    anonymous.permissions = PERMS.iter().map(|s| s.to_string()).collect();
    sees_nothing(app, &fx, "anonymous", &anonymous, "", group, &posted).await;

    // A removed member sees nothing once removed (and something before).
    if members > 2 {
        let before = gather(
            app,
            &removed.ctx,
            thread_query(&fx.message),
            &[("conversation", group.to_string())],
            50,
        )
        .await;
        assert_eq!(before.len(), messages, "a member before removal");
        assert!(
            fx.groups
                .remove_as(group, removed.id, &creator.ctx)
                .await
                .unwrap()
        );
        sees_nothing(
            app,
            &fx,
            "removed",
            &removed.ctx,
            &removed.cookies,
            group,
            &posted,
        )
        .await;
    }
}

#[test]
fn a_two_member_conversation_is_private_to_its_members() {
    run_test(async {
        exercise(shared_app().await, "two", 2, 6).await;
    });
}

#[test]
fn a_fifty_member_conversation_is_private_to_its_members() {
    run_test(async {
        exercise(shared_app().await, "fifty", MAX_MEMBERS as usize, 6).await;
    });
}

#[test]
fn the_fifty_first_member_is_refused() {
    run_test(async {
        let app = shared_app().await;
        let fx = Fixture::new(app, "cap").await;
        let creator = fx.person(app).await;
        let group = fx.conversation_of(&creator, "full").await;
        for id in fx.bare_users(MAX_MEMBERS as usize - 1).await {
            fx.groups
                .add_as(group, id, &[], &creator.ctx)
                .await
                .expect("member within the limit");
        }
        let extra = fx.bare_users(1).await[0];
        let refused = fx
            .groups
            .add_as(group, extra, &[], &creator.ctx)
            .await
            .unwrap_err();
        assert_eq!(
            refused.downcast_ref::<GroupError>(),
            Some(&GroupError::MemberLimit(MAX_MEMBERS))
        );
        assert_eq!(
            fx.groups.stats(group).await.unwrap().unwrap().member_count,
            MAX_MEMBERS as i32
        );
    });
}

#[test]
fn a_message_moves_last_activity_and_never_resaves_the_group() {
    run_test(async {
        let app = shared_app().await;
        let fx = Fixture::new(app, "act").await;
        let creator = fx.person(app).await;
        let group = fx.conversation_of(&creator, "busy").await;
        let state = || async {
            let item = Item::find_by_id(&app.db, group).await.unwrap().unwrap();
            let revisions: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM item_revision WHERE item_id = $1")
                    .bind(group)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            (item.changed, item.current_revision_id, revisions)
        };
        // An old activity time, so a move is certain.
        sqlx::query("UPDATE group_stats SET last_activity = 1000 WHERE group_id = $1")
            .bind(group)
            .execute(&app.db)
            .await
            .unwrap();
        let before = state().await;
        let first = fx.post(group, &creator, 1).await;
        let stats = fx.groups.stats(group).await.unwrap().unwrap();
        assert!(stats.last_activity > 1000, "a message moves last_activity");
        assert_eq!(stats.content_count, 1);
        assert_eq!(state().await, before, "a message re-saved the group item");

        // Another message does it again, and the author, only, may edit it.
        sqlx::query("UPDATE group_stats SET last_activity = 1000 WHERE group_id = $1")
            .bind(group)
            .execute(&app.db)
            .await
            .unwrap();
        let second_poster = fx.person(app).await;
        fx.groups
            .add_as(group, second_poster.id, &[], &creator.ctx)
            .await
            .unwrap();
        // Adding the member moved it; set it back so only the reply can.
        sqlx::query("UPDATE group_stats SET last_activity = 1000 WHERE group_id = $1")
            .bind(group)
            .execute(&app.db)
            .await
            .unwrap();
        let reply = fx.post(group, &second_poster, 2).await;
        assert!(fx.groups.stats(group).await.unwrap().unwrap().last_activity > 1000);
        assert_eq!(state().await, before, "the group item is never re-saved");

        let items = app.state.items();
        let mine = Item::find_by_id(&app.db, first).await.unwrap().unwrap();
        let theirs = Item::find_by_id(&app.db, reply).await.unwrap().unwrap();
        for (item, author, other) in [
            (&mine, &creator, &second_poster),
            (&theirs, &second_poster, &creator),
        ] {
            for op in ["edit", "delete"] {
                assert!(
                    items.check_access(item, op, &author.ctx).await.unwrap(),
                    "the author may {op} their message"
                );
                assert!(
                    !items.check_access(item, op, &other.ctx).await.unwrap(),
                    "another member may not {op} it"
                );
            }
            assert!(items.check_access(item, "view", &other.ctx).await.unwrap());
        }
    });
}

// ---------------------------------------------------------------------------
// SQL shape
// ---------------------------------------------------------------------------

fn viewer() -> (Uuid, UserContext) {
    let me = Uuid::parse_str("0193a5a0-0000-7000-8000-0000000000aa").unwrap();
    (me, UserContext::authenticated(me, vec![]))
}

#[test]
fn the_inbox_is_one_exists_one_join_and_a_sort_on_last_activity() {
    conversation::register_gather_tables();
    let (me, who) = viewer();
    let mut json = inbox_query("conversation");
    // The service resolves `current_user` before the builder runs.
    json["relationships"][0]["conditions"][1]["value"] = serde_json::json!(me.to_string());
    let definition: QueryDefinition = serde_json::from_value(json).unwrap();
    let sql = GatherQueryBuilder::new(definition, LIVE_STAGE_ID)
        .with_viewer(Some(who))
        .build(1, 21);
    println!("inbox:\n{sql}\n");
    assert_eq!(
        sql,
        "SELECT \"item\".*, COALESCE((SELECT \"_n\".\"value\" FROM \"item_aggregate\" AS \"_n\" WHERE \
         \"_n\".\"name\" = 'comments' AND \"_n\".\"key\" = CAST(\"item\".\"id\" AS text) AND \
         \"_n\".\"scope\" = 'public'), 0) AS \"comment_count\", \
         \"item\".\"id\" AS \"_access_id\", \"item\".\"type\" AS \"_access_type\", \
         \"item\".\"status\" AS \"_access_status\", \"item\".\"author_id\" AS \"_access_author_id\", \
         \"item\".\"stage_id\" AS \"_access_stage_id\", \"item\".\"kind\" AS \"_access_kind\" FROM \"item\" INNER JOIN \"group_stats\" AS \"stats\" ON \
         \"item\".\"id\" = \"stats\".\"group_id\" WHERE \"item\".\"status\" = '1' AND \
         \"item\".\"stage_id\" = '0193a5a0-0000-7000-8000-000000000001' AND (item.kind = 0) AND \
         \"item\".\"type\" = 'conversation' AND EXISTS(SELECT 1 FROM \"group_relationship\" AS \"me\" \
         WHERE \"me\".\"group_id\" = \"item\".\"id\" AND \"me\".\"kind\" = 'member' AND \
         \"me\".\"target_id\" = '0193a5a0-0000-7000-8000-0000000000aa' AND \"me\".\"state\" = \
         'active') ORDER BY \"stats\".\"last_activity\" DESC, \"item\".\"id\" DESC LIMIT 21 OFFSET 0"
    );
}

#[test]
fn the_thread_is_one_exists_and_a_sort_on_created() {
    conversation::register_gather_tables();
    let group = "0193a5a0-0000-7000-8000-0000000000bb";
    let mut json = thread_query("message");
    json["relationships"][0]["conditions"][1]["value"] = serde_json::json!(group);
    let definition: QueryDefinition = serde_json::from_value(json).unwrap();
    let sql = GatherQueryBuilder::new(definition, LIVE_STAGE_ID).build(1, 51);
    println!("thread:\n{sql}\n");
    assert_eq!(
        sql,
        "SELECT \"item\".*, COALESCE((SELECT \"_n\".\"value\" FROM \"item_aggregate\" AS \"_n\" WHERE \
         \"_n\".\"name\" = 'comments' AND \"_n\".\"key\" = CAST(\"item\".\"id\" AS text) AND \
         \"_n\".\"scope\" = 'public'), 0) AS \"comment_count\", \
         \"item\".\"id\" AS \"_access_id\", \"item\".\"type\" AS \"_access_type\", \
         \"item\".\"status\" AS \"_access_status\", \"item\".\"author_id\" AS \"_access_author_id\", \
         \"item\".\"stage_id\" AS \"_access_stage_id\", \"item\".\"kind\" AS \"_access_kind\" FROM \"item\" WHERE \"item\".\"status\" = '1' AND \
         \"item\".\"stage_id\" = '0193a5a0-0000-7000-8000-000000000001' AND (item.kind = 0) AND \
         \"item\".\"type\" = 'message' AND EXISTS(SELECT 1 FROM \"group_relationship\" AS \"thread\" \
         WHERE \"thread\".\"target_id\" = \"item\".\"id\" AND \"thread\".\"kind\" = 'content' AND \
         \"thread\".\"group_id\" = '0193a5a0-0000-7000-8000-0000000000bb') \
         ORDER BY \"item\".\"created\" DESC, \"item\".\"id\" DESC LIMIT 51 OFFSET 0"
    );
}
