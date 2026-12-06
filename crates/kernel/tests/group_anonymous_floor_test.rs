#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The anonymous floor of group access (B485a): in a group type that is not
//! private, every viewer holds at least what the type's outsider roles mapped
//! from `anonymous user` grant. A signed in person, a pending member, an
//! invited member and an active member whose site roles map no insider role
//! all see a public group and its content wherever the anonymous visitor
//! does: the item page, `GET /api/v1/items`, a Gather listing and search. A
//! private type has no floor: none of them sees anything there. An
//! unpublished group nobody belongs to stays hidden from all of them.
//!
//! Requires Postgres + Redis (the shared `TestApp`).

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode};
use common::{defer_cleanup, run_test, shared_app};
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use trovato_kernel::gather::{
    DisplayFormat, FilterOperator, FilterValue, PagerConfig, PagerStyle, QueryContext,
    QueryDefinition, QueryDisplay, QueryFilter,
};
use trovato_kernel::group::{
    GroupContentType, GroupRole, GroupType, GroupVisibility, MemberState, RoleScope,
};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, ItemType, User};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const ANON: &str = "anonymous user";
const PERMS: [&str; 2] = ["access content", "search content"];

/// Everything the test made, removed by [`Fixture::cleanup`].
#[derive(Clone)]
struct Fixture {
    db: sqlx::PgPool,
    groups: Arc<trovato_kernel::group::GroupService>,
    marker: String,
    /// The content type, then the public group type, then the private one.
    types: Vec<String>,
    users: Arc<Mutex<Vec<Uuid>>>,
}

impl Fixture {
    async fn new(app: &'static common::TestApp) -> Self {
        let sfx = Uuid::now_v7().simple().to_string();
        let sfx = sfx[sfx.len() - 10..].to_string();
        let fixture = Self {
            db: app.db.clone(),
            groups: app.state.groups().clone(),
            marker: format!("B485f{sfx}"),
            types: vec![
                format!("b485d{sfx}"),
                format!("b485p{sfx}"),
                format!("b485q{sfx}"),
            ],
            users: Arc::default(),
        };
        let deferred = fixture.clone();
        defer_cleanup(move || async move { deferred.cleanup().await });
        app.state
            .content_types()
            .create(
                fixture.doc(),
                "B485a doc",
                None,
                serde_json::json!({ "fields": [] }),
            )
            .await
            .expect("create doc type");
        fixture
    }

    fn doc(&self) -> &str {
        &self.types[0]
    }

    /// A group type holding the doc type whose only role is the outsider
    /// role `public`, mapped from `anonymous user` alone, granting
    /// `view group` and `view content`. No insider role: an active member's
    /// site roles map nothing inside.
    fn group_type(&self, name: &str, visibility: GroupVisibility) -> GroupType {
        let mut t = GroupType::new(name, "Trip", visibility);
        t.content_types = vec![GroupContentType {
            item_type: self.doc().to_string(),
            cardinality: 1,
        }];
        t.roles = vec![GroupRole {
            name: "public".into(),
            label: "public".into(),
            scope: RoleScope::Outsider,
            site_roles: vec![ANON.into()],
            admin: false,
            permissions: vec!["view group".into(), "view content".into()],
        }];
        t
    }

    /// A real user holding `PERMS`, signed in: their cookies and context.
    async fn person(&self, app: &common::TestApp) -> (String, UserContext) {
        let (id, cookies) = common::user_holding(app, "b485floor", &PERMS).await;
        self.users.lock().unwrap().push(id);
        (cookies, context_of(app, id).await)
    }

    async fn item(&self, app: &common::TestApp, title: &str) -> Uuid {
        app.state
            .items()
            .create(
                CreateItem {
                    item_type: self.doc().to_string(),
                    title: format!("{} {title}", self.marker),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({})),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: Some("B485a floor test".to_string()),
                },
                &UserContext::administrator(Uuid::nil(), vec![]),
            )
            .await
            .expect("create item")
            .id
    }

    async fn cleanup(&self) {
        let like = format!("%{}%", self.marker);
        let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE title LIKE $1")
            .bind(&like)
            .fetch_all(&self.db)
            .await
            .unwrap_or_default();
        for t in &self.types[1..] {
            let _ = self.groups.delete_type(t).await;
        }
        let users: Vec<Uuid> = self.users.lock().unwrap().clone();
        sqlx::query(
            "DELETE FROM group_relationship WHERE group_id = ANY($1) \
             OR (target_type = 'item' AND target_id = ANY($1)) \
             OR (target_type = 'user' AND target_id = ANY($2))",
        )
        .bind(&ids)
        .bind(&users)
        .execute(&self.db)
        .await
        .ok();
        sqlx::query("DELETE FROM group_stats WHERE group_id = ANY($1)")
            .bind(&ids)
            .execute(&self.db)
            .await
            .ok();
        sqlx::query("DELETE FROM item WHERE id = ANY($1) OR author_id = ANY($2)")
            .bind(&ids)
            .bind(&users)
            .execute(&self.db)
            .await
            .ok();
        for t in &self.types {
            let _ = ItemType::delete(&self.db, t).await;
        }
        sqlx::query("DELETE FROM users WHERE id = ANY($1)")
            .bind(&users)
            .execute(&self.db)
            .await
            .ok();
    }

    /// Clean up now and assert nothing this fixture made is left.
    async fn cleanup_and_check(&self) {
        self.cleanup().await;
        let users: Vec<Uuid> = self.users.lock().unwrap().clone();
        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM item WHERE title LIKE $1) \
             + (SELECT COUNT(*) FROM group_relationship \
                WHERE target_type = 'user' AND target_id = ANY($2)) \
             + (SELECT COUNT(*) FROM group_type WHERE machine_name = ANY($3)) \
             + (SELECT COUNT(*) FROM item_type WHERE type = ANY($3)) \
             + (SELECT COUNT(*) FROM users WHERE id = ANY($2))",
        )
        .bind(format!("%{}%", self.marker))
        .bind(&users)
        .bind(&self.types)
        .fetch_one(&self.db)
        .await
        .expect("leftover count");
        assert_eq!(left, 0, "the fixture leaves nothing behind");
    }
}

async fn context_of(app: &common::TestApp, id: Uuid) -> UserContext {
    let user = User::find_by_id(&app.db, id)
        .await
        .expect("load user")
        .expect("user exists");
    trovato_kernel::routes::helpers::user_context_for(&app.state, &user).await
}

async fn get(app: &common::TestApp, path: &str, cookies: &str) -> (StatusCode, String) {
    let response = app
        .request_with_cookies(
            Request::builder()
                .uri(path)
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

/// The ids on one page of a JSON listing.
fn page_ids(body: &str) -> BTreeSet<Uuid> {
    let v: serde_json::Value = serde_json::from_str(body).expect("page json");
    v["data"]
        .as_array()
        .expect("page data")
        .iter()
        .filter_map(|e| e["id"].as_str())
        .map(|s| Uuid::parse_str(s).unwrap())
        .collect()
}

/// What `viewer` gets from a real Gather over titles containing `marker`.
async fn gather_ids(app: &common::TestApp, viewer: &UserContext, marker: &str) -> BTreeSet<Uuid> {
    let definition = QueryDefinition {
        base_table: "item".to_string(),
        item_type: None,
        filters: vec![QueryFilter {
            table_alias: None,
            field: "title".to_string(),
            operator: FilterOperator::Contains,
            value: FilterValue::String(marker.to_string()),
            exposed: false,
            exposed_label: None,
            widget: Default::default(),
        }],
        stage_aware: true,
        ..Default::default()
    };
    let display = QueryDisplay {
        format: DisplayFormat::Table,
        items_per_page: Some(100),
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
    };
    let ctx = QueryContext {
        current_user_id: viewer.authenticated.then_some(viewer.id),
        viewer: Some(viewer.clone()),
        url_args: HashMap::new(),
        language: None,
        ..Default::default()
    };
    app.state
        .gather()
        .execute_definition(
            &definition,
            &display,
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

/// What `viewer` finds by searching `q` through the search service.
async fn search_ids(app: &common::TestApp, viewer: &UserContext, q: &str) -> BTreeSet<Uuid> {
    let visibility = app
        .state
        .items()
        .search_visibility(viewer, &[LIVE_STAGE_ID])
        .await;
    let found = app
        .state
        .search()
        .search_unrecorded(q, &visibility, 50, 0)
        .await
        .expect("search runs");
    found.results.iter().map(|r| r.id).collect()
}

/// One viewer: a name for messages, their cookies and their context.
struct Viewer {
    who: &'static str,
    cookies: String,
    ctx: UserContext,
}

/// The items a viewer should and should not see, with their titles.
struct Expect<'a> {
    /// (id, title word, item type) of each item.
    items: &'a [(Uuid, &'a str, &'a str)],
    seen: bool,
}

/// Assert `v` sees every item in `e` (or none of them) through the item
/// page, `GET /api/v1/items`, a Gather listing, the search service and the
/// `/search` page.
async fn assert_sees(app: &common::TestApp, fx: &Fixture, v: &Viewer, e: Expect<'_>) {
    let who = v.who;
    let gathered = gather_ids(app, &v.ctx, &fx.marker).await;
    let searched = search_ids(app, &v.ctx, &format!("{} lantern", fx.marker)).await;
    let (status, search_page) = get(
        app,
        &format!("/search?q={}+lantern&limit=50", fx.marker),
        &v.cookies,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{who} /search: {search_page}");
    for &(id, word, item_type) in e.items {
        let (status, body) = get(app, &format!("/item/{id}"), &v.cookies).await;
        if e.seen {
            assert_eq!(status, StatusCode::OK, "{who} item page {word}: {body}");
        } else {
            assert_eq!(status, StatusCode::NOT_FOUND, "{who} item page {word}");
        }

        let path = format!("/api/v1/items?type={item_type}&per_page=100");
        let (status, body) = get(app, &path, &v.cookies).await;
        assert_eq!(status, StatusCode::OK, "{who} {path}: {body}");
        assert_eq!(
            page_ids(&body).contains(&id),
            e.seen,
            "{who} {path} lists {word}: {body}"
        );

        assert_eq!(gathered.contains(&id), e.seen, "{who} gather lists {word}");
        assert_eq!(searched.contains(&id), e.seen, "{who} search finds {word}");
        assert_eq!(
            search_page.contains(word),
            e.seen,
            "{who} /search shows {word}"
        );
    }
}

#[test]
fn signed_in_viewers_and_members_never_see_less_than_anonymous() {
    run_test(async {
        let app = shared_app().await;
        let fx = Fixture::new(app).await;
        let groups = app.state.groups();
        let (public_type, private_type) = (fx.types[1].clone(), fx.types[2].clone());
        groups
            .save_type(&fx.group_type(&public_type, GroupVisibility::Public))
            .await
            .expect("save public type");
        groups
            .save_type(&fx.group_type(&private_type, GroupVisibility::Private))
            .await
            .expect("save private type");
        let creator = UserContext::administrator(Uuid::nil(), vec![]);

        // Each word is unique to one item, so a page showing it shows that
        // item.
        let trip = groups
            .create_group(
                &public_type,
                &format!("{} lantern ptripw", fx.marker),
                1,
                &creator,
            )
            .await
            .expect("public group")
            .id;
        let note = fx.item(app, "lantern pnotew").await;
        groups.add_content(trip, note).await.expect("add content");
        let secret = groups
            .create_group(
                &private_type,
                &format!("{} lantern qtripw", fx.marker),
                1,
                &creator,
            )
            .await
            .expect("private group")
            .id;
        let hidden = fx.item(app, "lantern qnotew").await;
        groups
            .add_content(secret, hidden)
            .await
            .expect("add private content");
        let draft = groups
            .create_group(
                &public_type,
                &format!("{} lantern ddraftw", fx.marker),
                0,
                &creator,
            )
            .await
            .expect("unpublished group")
            .id;

        let (outsider_cookies, outsider) = fx.person(app).await;
        let (pending_cookies, pending) = fx.person(app).await;
        let (invited_cookies, invited) = fx.person(app).await;
        let (member_cookies, member) = fx.person(app).await;
        for g in [trip, secret] {
            groups
                .add_member(g, pending.id, MemberState::Pending)
                .await
                .expect("pending member");
            groups
                .add_member(g, invited.id, MemberState::Invited)
                .await
                .expect("invited member");
            groups
                .add_member(g, member.id, MemberState::Active)
                .await
                .expect("active member");
        }
        // Nobody belongs to the unpublished group.
        let draft_members: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM group_relationship WHERE group_id = $1 AND kind = 'member'",
        )
        .bind(draft)
        .fetch_one(&app.db)
        .await
        .expect("count draft members");
        assert_eq!(draft_members, 0, "the unpublished group has no members");

        let anonymous = Viewer {
            who: "anonymous",
            cookies: String::new(),
            ctx: trovato_kernel::routes::helpers::anonymous_user_context(&app.state).await,
        };
        let signed_in = [
            Viewer {
                who: "signed in non member",
                cookies: outsider_cookies,
                ctx: outsider,
            },
            Viewer {
                who: "pending member",
                cookies: pending_cookies,
                ctx: pending,
            },
            Viewer {
                who: "invited member",
                cookies: invited_cookies,
                ctx: invited,
            },
            Viewer {
                who: "active member with no insider role",
                cookies: member_cookies,
                ctx: member,
            },
        ];

        let public_items = [
            (trip, "ptripw", public_type.as_str()),
            (note, "pnotew", fx.doc()),
        ];
        let private_items = [
            (secret, "qtripw", private_type.as_str()),
            (hidden, "qnotew", fx.doc()),
        ];
        let draft_items = [(draft, "ddraftw", public_type.as_str())];

        // The anonymous visitor sees the public group and its content: the
        // floor every other viewer is held to.
        assert_sees(
            app,
            &fx,
            &anonymous,
            Expect {
                items: &public_items,
                seen: true,
            },
        )
        .await;
        for v in std::iter::once(&anonymous).chain(signed_in.iter()) {
            assert_sees(
                app,
                &fx,
                v,
                Expect {
                    items: &public_items,
                    seen: true,
                },
            )
            .await;
            // A private type has no floor.
            assert_sees(
                app,
                &fx,
                v,
                Expect {
                    items: &private_items,
                    seen: false,
                },
            )
            .await;
            // An unpublished group with no members is hidden from all.
            assert_sees(
                app,
                &fx,
                v,
                Expect {
                    items: &draft_items,
                    seen: false,
                },
            )
            .await;
        }

        fx.cleanup_and_check().await;
    });
}
