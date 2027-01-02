#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Groups (B298b): a private group's item never leaks through a listing, and
//! the grants behind the group predicate are cached per user with exact
//! invalidation.
//!
//! - Leaks: an outsider and a pending member search, list, autocomplete and
//!   gather; the anonymous visitor reads the sitemap and the Pagefind export.
//!   None of them sees the private item, its words in a search snippet, or
//!   it counted in a total. An active member sees it, so the fixture is not
//!   simply empty.
//! - Cache: a membership change is visible on the next listing, and a change
//!   for one user leaves another's cached grants where they were.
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
use trovato_kernel::group::{GroupRole, GroupType, GroupVisibility, MemberState, RoleScope};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, User};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const AUTH: &str = "authenticated";
const ANON: &str = "anonymous";
const PERMS: [&str; 2] = ["access content", "search content"];

/// Everything one test made, removed by [`Fixture::cleanup`].
#[derive(Clone)]
struct Fixture {
    db: sqlx::PgPool,
    groups: Arc<trovato_kernel::group::GroupService>,
    marker: String,
    types: Vec<String>,
    users: Arc<Mutex<Vec<Uuid>>>,
}

impl Fixture {
    async fn new(app: &'static common::TestApp, tag: &str) -> Self {
        let sfx = Uuid::now_v7().simple().to_string();
        let sfx = sfx[sfx.len() - 10..].to_string();
        let fixture = Self {
            db: app.db.clone(),
            groups: app.state.groups().clone(),
            marker: format!("B298{tag}{sfx}"),
            types: vec![
                format!("b298{tag}d{sfx}"),
                format!("b298{tag}g{sfx}"),
                format!("b298{tag}h{sfx}"),
            ],
            users: Arc::default(),
        };
        let deferred = fixture.clone();
        defer_cleanup(move || async move {
            deferred.cleanup().await;
        });
        app.state
            .content_types()
            .replace(
                fixture.doc(),
                "B298b doc",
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

    fn group_type(&self) -> &str {
        &self.types[1]
    }

    /// A second group type, for what must not touch the first.
    fn second_type(&self) -> &str {
        &self.types[2]
    }

    /// A private group type holding the doc type: members view its content.
    fn private_type(&self) -> GroupType {
        self.private_type_named(self.group_type())
    }

    /// [`Self::private_type`], named `name`.
    fn private_type_named(&self, name: &str) -> GroupType {
        let mut t = GroupType::new(name, "Private", GroupVisibility::Private);
        t.content_types = vec![trovato_kernel::group::GroupContentType {
            item_type: self.doc().to_string(),
            cardinality: 1,
        }];
        t.roles = vec![
            GroupRole {
                name: "visitor".into(),
                label: "visitor".into(),
                scope: RoleScope::Outsider,
                site_roles: vec![ANON.into(), AUTH.into()],
                admin: false,
                permissions: vec!["view group".into(), "view content".into()],
            },
            GroupRole {
                name: "member".into(),
                label: "member".into(),
                scope: RoleScope::Insider,
                site_roles: vec![AUTH.into()],
                admin: false,
                permissions: vec!["view group".into(), "view content".into()],
            },
        ];
        t
    }

    /// A real user holding `PERMS`, signed in: their cookies and context.
    async fn person(&self, app: &common::TestApp) -> (String, UserContext) {
        let (id, cookies) = common::user_holding(app, "b298leak", &PERMS).await;
        self.users.lock().unwrap().push(id);
        (cookies, context_of(app, id).await)
    }

    async fn item(
        &self,
        app: &common::TestApp,
        item_type: &str,
        title: &str,
        author: Uuid,
    ) -> Uuid {
        app.state
            .items()
            .create(
                CreateItem {
                    item_type: item_type.to_string(),
                    title: format!("{} {title}", self.marker),
                    author_id: author,
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(serde_json::json!({})),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: Some("B298b leak test".to_string()),
                },
                &UserContext::administrator(Uuid::nil(), vec![]),
            )
            .await
            .expect("create item")
            .id
    }

    /// Remove everything this fixture made. Every step runs even when one
    /// before it fails; the failures are returned, for
    /// [`Self::cleanup_and_check`] to name.
    async fn cleanup(&self) -> Vec<String> {
        let mut failed = Vec::new();
        let mut note = |step: &str, result: anyhow::Result<()>| {
            if let Err(e) = result {
                failed.push(format!("{step}: {e:#}"));
            }
        };
        let like = format!("%{}%", self.marker);
        let ids: Vec<Uuid> = match sqlx::query_scalar("SELECT id FROM item WHERE title LIKE $1")
            .bind(&like)
            .fetch_all(&self.db)
            .await
        {
            Ok(ids) => ids,
            Err(e) => {
                note("find the items", Err(e.into()));
                Vec::new()
            }
        };
        for t in &self.types[1..] {
            note(
                &format!("delete group type {t}"),
                self.groups.delete_type(t).await.map(|_| ()),
            );
        }
        let users: Vec<Uuid> = self.users.lock().unwrap().clone();
        note(
            "delete group relationships",
            sqlx::query(
                "DELETE FROM group_relationship WHERE group_id = ANY($1) \
                 OR (target_type = 'item' AND target_id = ANY($1)) \
                 OR (target_type = 'user' AND target_id = ANY($2))",
            )
            .bind(&ids)
            .bind(&users)
            .execute(&self.db)
            .await
            .map(|_| ())
            .map_err(Into::into),
        );
        note(
            "delete group stats",
            sqlx::query("DELETE FROM group_stats WHERE group_id = ANY($1)")
                .bind(&ids)
                .execute(&self.db)
                .await
                .map(|_| ())
                .map_err(Into::into),
        );
        note(
            "delete items",
            sqlx::query("DELETE FROM item WHERE id = ANY($1) OR author_id = ANY($2)")
                .bind(&ids)
                .bind(&users)
                .execute(&self.db)
                .await
                .map(|_| ())
                .map_err(Into::into),
        );
        for t in &self.types {
            note(
                &format!("delete item type {t}"),
                common::remove_type(&self.db, t).await.map(|_| ()),
            );
        }
        note(
            "delete users",
            sqlx::query("DELETE FROM users WHERE id = ANY($1)")
                .bind(&users)
                .execute(&self.db)
                .await
                .map(|_| ())
                .map_err(Into::into),
        );
        failed
    }

    /// Clean up now and assert nothing this fixture made is left. A step that
    /// failed (a connection the loaded pool could not hand out in time, say)
    /// is retried once: the cleanup is idempotent, and what this asserts is
    /// that nothing is left, not that the first attempt never stumbled.
    async fn cleanup_and_check(&self) {
        let mut failed = self.cleanup().await;
        if !failed.is_empty() {
            failed.extend(self.cleanup().await);
        }
        let users: Vec<Uuid> = self.users.lock().unwrap().clone();
        let left: (i64, i64, i64, i64, i64) = sqlx::query_as(
            "SELECT (SELECT COUNT(*) FROM item WHERE title LIKE $1), \
                    (SELECT COUNT(*) FROM group_relationship \
                     WHERE target_type = 'user' AND target_id = ANY($2)), \
                    (SELECT COUNT(*) FROM group_type WHERE machine_name = ANY($3)), \
                    (SELECT COUNT(*) FROM item_type WHERE type = ANY($3)), \
                    (SELECT COUNT(*) FROM users WHERE id = ANY($2))",
        )
        .bind(format!("%{}%", self.marker))
        .bind(&users)
        .bind(&self.types)
        .fetch_one(&self.db)
        .await
        .expect("leftover count");
        assert_eq!(
            left,
            (0, 0, 0, 0, 0),
            "the fixture leaves nothing behind (items, memberships, group types, item types, \
             users); the cleanup steps that failed: {failed:?}"
        );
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

fn page(body: &str) -> (BTreeSet<Uuid>, u64) {
    let v: serde_json::Value = serde_json::from_str(body).expect("page json");
    let ids = v["data"]
        .as_array()
        .expect("page data")
        .iter()
        .filter_map(|e| e["id"].as_str())
        .map(|s| Uuid::parse_str(s).unwrap())
        .collect();
    (ids, v["total"].as_u64().expect("page total"))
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
        layout: Default::default(),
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

/// What `viewer` finds by searching `q` through the search service, and its
/// total.
async fn search(app: &common::TestApp, viewer: &UserContext, q: &str) -> (BTreeSet<Uuid>, i64) {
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
    (found.results.iter().map(|r| r.id).collect(), found.total)
}

#[test]
fn a_private_group_item_never_leaks_through_a_listing() {
    run_test(async {
        let app = shared_app().await;
        let fx = Fixture::new(app, "leak").await;
        let groups = app.state.groups();
        groups
            .save_type(&fx.private_type())
            .await
            .expect("save group type");
        let creator = UserContext::administrator(Uuid::nil(), vec![]);
        let secret_word = format!("zq{}", &fx.marker[fx.marker.len() - 8..]);

        let (outsider_cookies, outsider) = fx.person(app).await;
        let (pending_cookies, pending) = fx.person(app).await;
        let (member_cookies, member) = fx.person(app).await;

        let group = groups
            .create_group(fx.group_type(), &format!("{} club", fx.marker), 1, &creator)
            .await
            .expect("create group")
            .id;
        // The private item shares the common word with a public one, and
        // carries a word of its own a snippet would show.
        let public = fx
            .item(app, fx.doc(), "lantern open notes", Uuid::nil())
            .await;
        let private = fx
            .item(
                app,
                fx.doc(),
                &format!("lantern {secret_word} plans"),
                Uuid::nil(),
            )
            .await;
        // Said on it, and on the public one.
        let said = format!("said{secret_word}");
        for host in [public, private] {
            let seed = common::comments::Seed::new(host, Uuid::nil(), &said);
            seed.store(&app.db).await;
        }
        groups
            .add_content(group, private)
            .await
            .expect("add content");
        groups
            .add_member(group, pending.id, MemberState::Pending)
            .await
            .expect("pending member");
        groups
            .add_member(group, member.id, MemberState::Active)
            .await
            .expect("active member");
        let q = format!("{} lantern", fx.marker);

        // Outsiders: the outsider and the pending member, alike.
        for (who, cookies, ctx) in [
            ("outsider", &outsider_cookies, &outsider),
            ("pending", &pending_cookies, &pending),
        ] {
            let (ids, total) = search(app, ctx, &q).await;
            assert_eq!(ids, BTreeSet::from([public]), "{who} search results");
            assert_eq!(total, 1, "{who} search total");
            let (ids, total) = search(app, ctx, &secret_word).await;
            assert!(ids.is_empty(), "{who} finds the private word");
            assert_eq!(total, 0, "{who} counts the private word");
            let (ids, total) = search(app, ctx, &said).await;
            assert_eq!(ids, BTreeSet::from([public]), "{who}, by the comments");
            assert_eq!(total, 1, "{who}, by the comments");

            let (status, body) =
                get(app, &format!("/api/v1/search?q={secret_word}"), cookies).await;
            assert_eq!(status, StatusCode::OK, "{who} search api: {body}");
            assert_eq!(page(&body).1, 0, "{who} search api total");
            let (status, body) = get(
                app,
                &format!("/api/v1/search?q={}+lantern", fx.marker),
                cookies,
            )
            .await;
            assert_eq!(status, StatusCode::OK, "{who} search api: {body}");
            assert!(
                !body.contains(&secret_word),
                "{who} sees the private word in a search answer: {body}"
            );
            assert_eq!(
                page(&body),
                (BTreeSet::from([public]), 1),
                "{who} search api"
            );

            for path in [
                format!("/api/v1/items?type={}&per_page=100", fx.doc()),
                format!("/api/v1/items/{}?per_page=100", fx.doc()),
            ] {
                let (status, body) = get(app, &path, cookies).await;
                assert_eq!(status, StatusCode::OK, "{who} {path}: {body}");
                assert_eq!(page(&body), (BTreeSet::from([public]), 1), "{who} {path}");
                assert!(!body.contains(&secret_word), "{who} {path}: {body}");
            }
            let path = format!(
                "/api/v1/items/autocomplete?type={}&q={}",
                fx.doc(),
                fx.marker
            );
            let (status, body) = get(app, &path, cookies).await;
            assert_eq!(status, StatusCode::OK, "{who} {path}: {body}");
            assert_eq!(page(&body), (BTreeSet::from([public]), 1), "{who} {path}");

            assert_eq!(
                gather_ids(app, ctx, &fx.marker).await,
                BTreeSet::from([public]),
                "{who} gather"
            );
        }

        // The anonymous visitor: the sitemap and the static index. The sitemap
        // at a chunk size of this test's own: the default site's list of where
        // its chunks start, which a request made before this test's items
        // existed may have left empty for a minute, would hide the public item
        // (B575bq).
        let xml = common::sitemap_at_own_chunk_size(app).await;
        assert!(
            !xml.contains(&format!("/item/{private}")),
            "the sitemap lists the private item"
        );
        assert!(
            !xml.contains(&format!("/item/{group}")),
            "the sitemap lists the private group"
        );
        assert!(
            xml.contains(&format!("/item/{public}")),
            "the sitemap lists the public item"
        );
        let docs = trovato_kernel::cron::indexable_documents_for(
            &app.db,
            app.state.items(),
            Some(&[public, private, group]),
        )
        .await
        .expect("pagefind documents");
        assert_eq!(
            docs.iter().map(|d| d.id).collect::<BTreeSet<_>>(),
            BTreeSet::from([public]),
            "the static index"
        );

        // The active member sees it everywhere.
        let (ids, total) = search(app, &member, &q).await;
        assert_eq!(ids, BTreeSet::from([public, private]), "member search");
        assert_eq!(total, 2, "member search total");
        let (ids, total) = search(app, &member, &said).await;
        assert_eq!(ids, BTreeSet::from([public, private]), "by the comments");
        assert_eq!(total, 2, "member, by the comments");
        let (_, body) = get(
            app,
            &format!("/api/v1/items?type={}&per_page=100", fx.doc()),
            &member_cookies,
        )
        .await;
        assert_eq!(page(&body), (BTreeSet::from([public, private]), 2));

        fx.cleanup_and_check().await;
    });
}

#[test]
fn grants_are_cached_per_user_and_invalidated_exactly() {
    run_test(async {
        let app = shared_app().await;
        let fx = Fixture::new(app, "cache").await;
        let groups = app.state.groups();
        let rules = app.state.items().group_rules();
        groups
            .save_type(&fx.private_type())
            .await
            .expect("save group type");
        let gt = fx.group_type();
        let creator = UserContext::administrator(Uuid::nil(), vec![]);
        let (a_cookies, a) = fx.person(app).await;
        let (_, b) = fx.person(app).await;

        let club = groups
            .create_group(gt, &format!("{} club", fx.marker), 1, &creator)
            .await
            .expect("create club")
            .id;
        let other = groups
            .create_group(gt, &format!("{} other", fx.marker), 1, &creator)
            .await
            .expect("create other")
            .id;
        let hidden = fx.item(app, fx.doc(), "lantern hidden", Uuid::nil()).await;
        groups.add_content(club, hidden).await.expect("add content");
        groups
            .add_member(other, b.id, MemberState::Active)
            .await
            .expect("b joins other");
        let q = format!("{} lantern", fx.marker);

        // Warm both users' grants with a listing each.
        assert!(search(app, &a, &q).await.0.is_empty(), "a sees nothing yet");
        search(app, &b, &q).await;
        let a_before = rules
            .cached_grants(&a, gt)
            .await
            .expect("a's grants cached");
        let b_before = rules
            .cached_grants(&b, gt)
            .await
            .expect("b's grants cached");
        assert!(!a_before.member);
        assert!(b_before.member);
        // Nothing per membership reaches the SQL.
        let sql = groups
            .access_predicate("view", &b, None)
            .await
            .expect("predicate")
            .expect("a predicate");
        assert!(!sql.contains(&other.to_string()), "{sql}");

        // A joins: their grants are retired, B's stay, and the next listing
        // shows it.
        groups
            .add_member(club, a.id, MemberState::Active)
            .await
            .expect("a joins");
        assert!(
            rules.cached_grants(&a, gt).await.is_none(),
            "a's grants kept"
        );
        assert_eq!(
            rules.cached_grants(&b, gt).await.as_ref(),
            Some(&b_before),
            "b's grants went with a's change"
        );
        assert_eq!(search(app, &a, &q).await, (BTreeSet::from([hidden]), 1));
        let (_, body) = get(
            app,
            &format!("/api/v1/items?type={}&per_page=100", fx.doc()),
            &a_cookies,
        )
        .await;
        assert_eq!(page(&body), (BTreeSet::from([hidden]), 1), "a's rest list");
        let a_member = rules
            .cached_grants(&a, gt)
            .await
            .expect("a's grants cached again");
        assert!(a_member.member);
        assert_ne!(a_member.members_digest, a_before.members_digest);

        // A pending membership is no membership.
        groups
            .add_member(club, a.id, MemberState::Pending)
            .await
            .expect("a pending");
        assert!(rules.cached_grants(&a, gt).await.is_none());
        assert_eq!(rules.cached_grants(&b, gt).await.as_ref(), Some(&b_before));
        assert_eq!(search(app, &a, &q).await, (BTreeSet::new(), 0));

        // Removing a membership and changing individual roles are user
        // changes too.
        groups.remove_member(club, a.id).await.expect("remove a");
        assert!(rules.cached_grants(&a, gt).await.is_none());
        search(app, &a, &q).await;
        groups
            .set_individual_roles(other, b.id, &[])
            .await
            .expect("b's roles");
        assert!(
            rules.cached_grants(&b, gt).await.is_none(),
            "b's role change"
        );
        assert!(rules.cached_grants(&a, gt).await.is_some(), "a kept theirs");

        // Saving the type retires every grant in it, through its epoch:
        // saved unchanged, the type's hash stays the same, so only the
        // epoch can move the key.
        search(app, &b, &q).await;
        assert!(rules.cached_grants(&b, gt).await.is_some());
        groups
            .save_type(&fx.private_type())
            .await
            .expect("save the type again");
        assert!(
            rules.cached_grants(&a, gt).await.is_none(),
            "a after saving"
        );
        assert!(
            rules.cached_grants(&b, gt).await.is_none(),
            "b after saving"
        );

        fx.cleanup_and_check().await;
    });
}

/// A fill that read a user's memberships before a change, and stores its
/// grants after the change has committed, cannot hide the change.
#[test]
fn a_fill_racing_a_membership_change_never_hides_it() {
    run_test(async {
        let app = shared_app().await;
        let fx = Fixture::new(app, "race").await;
        let groups = app.state.groups();
        let rules = app.state.items().group_rules();
        groups
            .save_type(&fx.private_type())
            .await
            .expect("save group type");
        let gt = fx.group_type();
        let creator = UserContext::administrator(Uuid::nil(), vec![]);
        let (_, a) = fx.person(app).await;
        let club = groups
            .create_group(gt, &format!("{} club", fx.marker), 1, &creator)
            .await
            .expect("create club")
            .id;
        let hidden = fx.item(app, fx.doc(), "lantern hidden", Uuid::nil()).await;
        groups.add_content(club, hidden).await.expect("add content");

        // The fill reads A as nobody's member, then A joins, then the fill
        // stores what it read.
        rules
            .fill_grants_paused("view", &a, async {
                groups
                    .add_member(club, a.id, MemberState::Active)
                    .await
                    .expect("a joins");
            })
            .await
            .expect("fill");
        assert!(
            rules.cached_grants(&a, gt).await.is_none(),
            "the stale fill is what the next listing reads"
        );
        let q = format!("{} lantern", fx.marker);
        assert_eq!(search(app, &a, &q).await, (BTreeSet::from([hidden]), 1));
        assert!(rules.cached_grants(&a, gt).await.unwrap().member);

        fx.cleanup_and_check().await;
    });
}

/// A change to one group type leaves every user's grants in another type
/// where they were.
#[test]
fn a_change_to_one_type_keeps_the_grants_of_another() {
    run_test(async {
        let app = shared_app().await;
        let fx = Fixture::new(app, "iso").await;
        let groups = app.state.groups();
        let rules = app.state.items().group_rules();
        let (first, second) = (fx.group_type(), fx.second_type());
        groups
            .save_type(&fx.private_type_named(first))
            .await
            .expect("save first");
        groups
            .save_type(&fx.private_type_named(second))
            .await
            .expect("save second");
        let (_, a) = fx.person(app).await;
        search(app, &a, &format!("{} lantern", fx.marker)).await;
        let kept = rules
            .cached_grants(&a, second)
            .await
            .expect("second type's grants cached");
        assert!(rules.cached_grants(&a, first).await.is_some());

        let mut changed = fx.private_type_named(first);
        changed.roles[1]
            .permissions
            .push("view own unpublished content".into());
        groups.save_type(&changed).await.expect("change first");
        assert!(rules.cached_grants(&a, first).await.is_none(), "first kept");
        assert_eq!(
            rules.cached_grants(&a, second).await,
            Some(kept),
            "the second type's grants went with the first type's change"
        );

        fx.cleanup_and_check().await;
    });
}

/// Making a group type private queues its groups and their content for the
/// static search index, so the next drain renders them under the new rule
/// rather than leaving the published index as it was.
#[test]
fn a_type_made_private_queues_its_items_for_the_static_index() {
    run_test(async {
        let app = shared_app().await;
        let fx = Fixture::new(app, "idx").await;
        let groups = app.state.groups();
        let mut public = fx.private_type();
        public.visibility = GroupVisibility::Public;
        groups.save_type(&public).await.expect("save public type");
        let creator = UserContext::administrator(Uuid::nil(), vec![]);
        let club = groups
            .create_group(fx.group_type(), &format!("{} club", fx.marker), 1, &creator)
            .await
            .expect("create club")
            .id;
        let item = fx.item(app, fx.doc(), "lantern", Uuid::nil()).await;
        groups.add_content(club, item).await.expect("add content");
        let ungrouped = fx.item(app, fx.doc(), "elsewhere", Uuid::nil()).await;
        // The queue as it stands after the writes, emptied for these items.
        let ids = vec![club, item, ungrouped];
        let clear = || async {
            sqlx::query("DELETE FROM search_index_queue WHERE item_id = ANY($1)")
                .bind(&ids)
                .execute(&app.db)
                .await
                .expect("clear queue rows");
        };
        clear().await;
        // The anonymous visitor sees the item while the type is public.
        let docs = trovato_kernel::cron::indexable_documents_for(
            &app.db,
            app.state.items(),
            Some(&[item]),
        )
        .await
        .expect("documents");
        assert_eq!(docs.len(), 1, "the public group's item is indexable");

        groups
            .save_type(&fx.private_type())
            .await
            .expect("make the type private");
        let queued: BTreeSet<Uuid> =
            sqlx::query_scalar("SELECT item_id FROM search_index_queue WHERE item_id = ANY($1)")
                .bind(&ids)
                .fetch_all(&app.db)
                .await
                .expect("queue rows")
                .into_iter()
                .collect();
        assert_eq!(queued, BTreeSet::from([club, item]), "queued for the index");
        // What the drain renders for them now: nothing.
        let docs = trovato_kernel::cron::indexable_documents_for(
            &app.db,
            app.state.items(),
            Some(&[club, item]),
        )
        .await
        .expect("documents");
        assert!(
            docs.is_empty(),
            "the private group's items are not indexable"
        );

        clear().await;
        fx.cleanup_and_check().await;
    });
}

/// The sitemap names only what the anonymous visitor may view: on a site
/// whose anonymous role lacks `access content`, not an ungrouped published
/// item either.
///
/// On a site of the test's own: the default site's list of where the sitemap's
/// chunks start, which a request made before this test's item existed may have
/// left empty for a minute, would hide the item (B575bq).
#[test]
fn the_sitemap_asks_the_item_check_without_access_content() {
    run_test(async {
        let app = shared_app().await;
        let site = sites(app, 1).await[0];
        let fx = Fixture::new(app, "map").await;
        let item = on(site, fx.item(app, fx.doc(), "lantern", Uuid::nil())).await;
        let mut anonymous = UserContext::anonymous();
        anonymous.permissions = vec!["access content".to_string()];
        let rows = on(
            site,
            trovato_kernel::routes::sitemap::sitemap_item_rows(&app.state, &anonymous),
        )
        .await
        .expect("sitemap rows");
        assert!(
            rows.iter().any(|(id, _)| *id == item),
            "listed with access content"
        );
        anonymous.permissions = Vec::new();
        let rows = on(
            site,
            trovato_kernel::routes::sitemap::sitemap_item_rows(&app.state, &anonymous),
        )
        .await
        .expect("sitemap rows");
        assert!(
            !rows.iter().any(|(id, _)| *id == item),
            "listed for a visitor the item check refuses"
        );
        fx.cleanup_and_check().await;
    });
}

/// Two sites, each a row of `tenant`, removed (with every group type and
/// relationship they own) after everything the calling test made on them:
/// register this before anything else, as cleanups run last first.
async fn two_sites(app: &common::TestApp) -> (Uuid, Uuid) {
    let made = sites(app, 2).await;
    (made[0], made[1])
}

/// `count` sites, as [`two_sites`] makes them; what their requests cached
/// goes with them.
async fn sites(app: &common::TestApp, count: usize) -> Vec<Uuid> {
    let sites: Vec<Uuid> = (0..count).map(|_| Uuid::now_v7()).collect();
    for id in &sites {
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(id)
            .bind(format!("bg4k-{}", id.simple()))
            .execute(&app.db)
            .await
            .expect("create a site");
    }
    let db = app.db.clone();
    let ids = sites.clone();
    defer_cleanup(move || async move {
        for sql in [
            "DELETE FROM item_revision WHERE tenant_id = ANY($1)",
            "DELETE FROM item WHERE tenant_id = ANY($1)",
            "DELETE FROM url_alias WHERE tenant_id = ANY($1)",
            "DELETE FROM tenant WHERE id = ANY($1)",
        ] {
            let _ = sqlx::query(sql).bind(&ids).execute(&db).await;
        }
        let redis_url = trovato_test_utils::env::redis_url();
        for id in &ids {
            common::forget_cached_keys(&redis_url, &format!("t:{id}:*")).await;
        }
    });
    sites
}

/// `fut` run inside site `tenant`'s request scope, boxed: the scoped futures
/// of a whole test would not fit on the test thread's stack.
async fn on<F: std::future::Future>(tenant: Uuid, fut: F) -> F::Output {
    trovato_kernel::tenant_scope::scope(on_site(tenant), Box::pin(fut)).await
}

fn on_site(tenant: Uuid) -> trovato_kernel::tenant_scope::Scope {
    trovato_kernel::tenant_scope::Scope {
        tenant,
        network_host: false,
    }
}

/// Hosted tenancy part 7 (BG4k): the same listings in `host` mode over two
/// sites, every call made inside the site's own request scope (what a
/// request on that site's host runs in). A owns a private type, B a public
/// one of the same machine name. A private item of A's group is hidden from
/// A's outsiders and listed for A's member; on B it is absent for everyone,
/// that member included, while B's own grouped item shows there and never
/// on A.
#[test]
fn a_private_group_item_stays_hidden_on_its_site_and_absent_on_another() {
    run_test(Box::pin(async {
        let app = shared_app().await;
        let (site_a, site_b) = two_sites(app).await;
        let f = Fixture::new(app, "h").await;

        on(site_a, f.groups.save_type(&f.private_type()))
            .await
            .expect("A's private type");
        let mut public = f.private_type();
        public.visibility = GroupVisibility::Public;
        on(site_b, f.groups.save_type(&public))
            .await
            .expect("B's public type of the same name");

        let (_, member) = f.person(app).await;
        let (_, outsider) = f.person(app).await;
        let admin = UserContext::administrator(Uuid::nil(), vec![]);
        let group_a = on(
            site_a,
            f.groups
                .create_group(f.group_type(), &format!("{} group A", f.marker), 1, &admin),
        )
        .await
        .expect("A's group")
        .id;
        let group_b = on(
            site_b,
            f.groups
                .create_group(f.group_type(), &format!("{} group B", f.marker), 1, &admin),
        )
        .await
        .expect("B's group")
        .id;
        let private_a = on(site_a, f.item(app, f.doc(), "private hush", Uuid::nil())).await;
        let shown_b = on(site_b, f.item(app, f.doc(), "shown hush", Uuid::nil())).await;
        on(site_a, f.groups.add_content(group_a, private_a))
            .await
            .expect("A's item in A's group");
        on(site_b, f.groups.add_content(group_b, shown_b))
            .await
            .expect("B's item in B's group");
        app.put_account_on_tenant(member.id, site_a).await;
        on(
            site_a,
            f.groups.add_member(group_a, member.id, MemberState::Active),
        )
        .await
        .expect("the member joins A's group");

        // On A: hidden from the outsider, listed and found for the member.
        let q = format!("{} hush", f.marker);
        let outsider_a = on(site_a, gather_ids(app, &outsider, &f.marker)).await;
        assert!(
            !outsider_a.contains(&private_a),
            "A's outsider lists the private item"
        );
        assert!(!outsider_a.contains(&shown_b), "A lists B's item");
        let (found, _) = on(site_a, search(app, &outsider, &q)).await;
        assert!(
            !found.contains(&private_a),
            "A's outsider finds the private item"
        );
        let member_a = on(site_a, gather_ids(app, &member, &f.marker)).await;
        assert!(
            member_a.contains(&private_a),
            "A's member does not list it: the fixture is empty"
        );
        let (found, _) = on(site_a, search(app, &member, &q)).await;
        assert!(
            found.contains(&private_a) && !found.contains(&shown_b),
            "A's member finds A's item alone: {found:?}"
        );

        // On B: A's item is absent for everyone, B's own is shown.
        for viewer in [&member, &outsider] {
            let listed = on(site_b, gather_ids(app, viewer, &f.marker)).await;
            assert!(!listed.contains(&private_a), "B lists A's private item");
            assert!(!listed.contains(&group_a), "B lists A's group");
            let (found, _) = on(site_b, search(app, viewer, &q)).await;
            assert!(!found.contains(&private_a), "B finds A's private item");
        }
        let outsider_b = on(site_b, gather_ids(app, &outsider, &f.marker)).await;
        assert!(
            outsider_b.contains(&shown_b),
            "B's public type hides B's item from its outsider"
        );
        let (found, _) = on(site_b, search(app, &outsider, &q)).await;
        assert!(
            found.contains(&shown_b),
            "B's outsider does not find B's item: {found:?}"
        );
    }));
}
