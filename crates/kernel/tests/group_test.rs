#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Groups (B298a): what a site can do with them, end to end.
//!
//! - a private group and its content are invisible to outsiders on item
//!   pages and in Gather, and visible to members;
//! - `bypass group access` sees through group rules;
//! - `max_members` refuses the member past the limit;
//! - adding and removing an item never re-saves it;
//! - a site with no group types runs the same Gather SQL as before;
//! - a listing of 50 grouped items costs the same number of queries as one
//!   of 50 ungrouped items.
//!
//! The agreement between the item check and the SQL predicate is
//! `group_access_agreement_test`. Requires Postgres + Redis.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test, shared_app};
use std::collections::{BTreeSet, HashMap};
use trovato_kernel::gather::{
    DisplayFormat, FilterOperator, FilterValue, GatherQueryBuilder, PagerConfig, PagerStyle,
    QueryContext, QueryDefinition, QueryDisplay, QueryFilter,
};
use trovato_kernel::group::{
    GroupContentType, GroupError, GroupRole, GroupType, GroupTypeSet, GroupVisibility, MemberState,
    RoleScope,
};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, Item, ItemType};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const AUTH: &str = "authenticated";
const ANON: &str = "anonymous";

fn role(name: &str, scope: RoleScope, site_roles: &[&str], perms: &[&str]) -> GroupRole {
    GroupRole {
        name: name.to_string(),
        label: name.to_string(),
        scope,
        site_roles: site_roles.iter().map(|s| s.to_string()).collect(),
        admin: false,
        permissions: perms.iter().map(|s| s.to_string()).collect(),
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

/// A unique suffix, a title marker, a content type and a group type name.
struct Names {
    marker: String,
    doc: String,
    group: String,
}

fn names(tag: &str) -> Names {
    let sfx = Uuid::now_v7().simple().to_string();
    let sfx = &sfx[sfx.len() - 10..];
    Names {
        marker: format!("B298{tag}{sfx}"),
        doc: format!("b298{tag}doc{sfx}"),
        group: format!("b298{tag}grp{sfx}"),
    }
}

/// Create the content type, and register the cleanup of everything the test
/// makes under `n`: its items (by title marker), group type, item types, and
/// the users in `users`, which it fills as the test creates them.
async fn setup(
    app: &'static common::TestApp,
    n: &Names,
) -> std::sync::Arc<std::sync::Mutex<Vec<Uuid>>> {
    let users = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Uuid>::new()));
    let (db, marker, doc, group, created) = (
        app.db.clone(),
        n.marker.clone(),
        n.doc.clone(),
        n.group.clone(),
        users.clone(),
    );
    defer_cleanup(move || async move {
        let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE title LIKE $1")
            .bind(format!("%{marker}%"))
            .fetch_all(&db)
            .await
            .unwrap_or_default();
        let _ = app.state.groups().delete_type(&group).await;
        sqlx::query("DELETE FROM item WHERE id = ANY($1)")
            .bind(&ids)
            .execute(&db)
            .await
            .ok();
        for t in [&doc, &group] {
            let _ = ItemType::delete(&db, t).await;
        }
        let users: Vec<Uuid> = created.lock().unwrap().clone();
        sqlx::query("DELETE FROM users WHERE id = ANY($1)")
            .bind(&users)
            .execute(&db)
            .await
            .ok();
        // Nothing of this test is left behind.
        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM item WHERE title LIKE $1) \
             + (SELECT COUNT(*) FROM group_type WHERE machine_name = $2) \
             + (SELECT COUNT(*) FROM item_type WHERE type = $2 OR type = $3) \
             + (SELECT COUNT(*) FROM group_relationship WHERE target_id = ANY($4)) \
             + (SELECT COUNT(*) FROM users WHERE id = ANY($4))",
        )
        .bind(format!("%{marker}%"))
        .bind(&group)
        .bind(&doc)
        .bind(&users)
        .fetch_one(&db)
        .await
        .unwrap_or(-1);
        assert_eq!(left, 0, "the test left rows behind");
    });
    app.state
        .content_types()
        .create(
            &n.doc,
            "B298 doc",
            None,
            serde_json::json!({ "fields": [] }),
        )
        .await
        .expect("create doc type");
    users
}

/// A signed in user holding `perms`, recorded for cleanup.
async fn user(
    app: &common::TestApp,
    users: &std::sync::Arc<std::sync::Mutex<Vec<Uuid>>>,
    prefix: &str,
    perms: &[&str],
) -> (Uuid, String) {
    let (id, cookies) = common::user_holding(app, prefix, perms).await;
    users.lock().unwrap().push(id);
    (id, cookies)
}

/// The context a request by `id` would carry.
fn ctx(id: Uuid, perms: &[&str]) -> UserContext {
    UserContext::authenticated(id, perms.iter().map(|s| s.to_string()).collect())
        .with_roles(vec![AUTH.to_string()])
}

async fn make_item(app: &common::TestApp, item_type: &str, title: String, status: i16) -> Uuid {
    let admin = UserContext::administrator(Uuid::nil(), vec![]);
    app.state
        .items()
        .create(
            CreateItem {
                item_type: item_type.to_string(),
                title,
                author_id: Uuid::nil(),
                status: Some(status),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("B298a group test".to_string()),
            },
            &admin,
        )
        .await
        .expect("create item")
        .id
}

async fn get_status(app: &common::TestApp, path: &str, cookies: &str, bucket: &str) -> StatusCode {
    app.request_with_cookies(
        Request::get(path)
            .header("x-forwarded-for", common::test_ip_for(bucket))
            .body(Body::empty())
            .unwrap(),
        cookies,
    )
    .await
    .status()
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

fn marker_definition(item_type: Option<&str>, marker: &str) -> QueryDefinition {
    QueryDefinition {
        base_table: "item".to_string(),
        item_type: item_type.map(String::from),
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
    }
}

async fn gather_ids(
    app: &common::TestApp,
    viewer: &UserContext,
    item_type: Option<&str>,
    marker: &str,
    per_page: u32,
) -> BTreeSet<Uuid> {
    let ctx = QueryContext {
        current_user_id: viewer.authenticated.then_some(viewer.id),
        viewer: Some(viewer.clone()),
        url_args: HashMap::new(),
        language: None,
        ..Default::default()
    };
    let result = app
        .state
        .gather()
        .execute_definition(
            &marker_definition(item_type, marker),
            &display(per_page),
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
        .filter_map(|v| v.get("id").and_then(|i| i.as_str()))
        .map(|s| Uuid::parse_str(s).unwrap())
        .collect()
}

/// A private type over `n.doc` whose insiders see everything published, and
/// whose outsider role would grant the same if the type were public.
fn private_type(n: &Names) -> GroupType {
    let mut t = GroupType::new(&n.group, "Private team", GroupVisibility::Private);
    t.content_types = vec![GroupContentType {
        item_type: n.doc.clone(),
        cardinality: 1,
    }];
    t.roles = vec![
        role(
            "visitor",
            RoleScope::Outsider,
            &[ANON, AUTH],
            &["view group", "view content"],
        ),
        role(
            "member",
            RoleScope::Insider,
            &[AUTH],
            &["view group", "view content"],
        ),
    ];
    t
}

#[test]
fn private_group_is_invisible_to_outsiders_on_item_pages_and_in_gather() {
    run_test(async {
        COUNTED.hold_shared().await;
        let app = shared_app().await;
        let n = names("priv");
        let users = setup(app, &n).await;
        let groups = app.state.groups();
        groups.save_type(&private_type(&n)).await.expect("type");

        let site = ["access content", "edit any content", "delete any content"];
        let (insider, insider_cookies) = user(app, &users, "b298-insider", &site).await;
        let (outsider, outsider_cookies) = user(app, &users, "b298-outsider", &site).await;

        let creator = UserContext::administrator(insider, vec![]);
        let g = groups
            .create_group(&n.group, &format!("{} team", n.marker), 1, &creator)
            .await
            .expect("group")
            .id;
        let p = make_item(app, &n.doc, format!("{} grouped", n.marker), 1).await;
        let u = make_item(app, &n.doc, format!("{} ungrouped", n.marker), 1).await;
        groups.add_content(g, p).await.expect("add content");
        assert_eq!(
            groups.membership(g, insider).await.unwrap(),
            Some(MemberState::Active),
            "the creator is the first member"
        );

        // Item pages.
        for id in [g, p] {
            let path = format!("/item/{id}");
            assert_ne!(
                get_status(app, &path, "", "b298-anon").await,
                StatusCode::OK,
                "anonymous must not see {path}"
            );
            assert_ne!(
                get_status(app, &path, &outsider_cookies, "b298-outsider").await,
                StatusCode::OK,
                "an outsider must not see {path}"
            );
            assert_eq!(
                get_status(app, &path, &insider_cookies, "b298-insider").await,
                StatusCode::OK,
                "a member sees {path}"
            );
        }
        assert_eq!(
            get_status(
                app,
                &format!("/item/{u}"),
                &outsider_cookies,
                "b298-outsider"
            )
            .await,
            StatusCode::OK,
            "ungrouped content is unaffected"
        );

        // Edit and delete: site permissions do not reach into the group.
        let item = Item::find_by_id(&app.db, p).await.unwrap().unwrap();
        for op in ["edit", "delete"] {
            assert!(
                !app.state
                    .items()
                    .check_access(&item, op, &ctx(outsider, &site))
                    .await
                    .unwrap(),
                "an outsider holding '{op} any content' may not {op} private group content"
            );
        }

        // Gather.
        let outsider_sees = gather_ids(app, &ctx(outsider, &site), None, &n.marker, 50).await;
        assert_eq!(
            outsider_sees,
            BTreeSet::from([u]),
            "the outsider sees only ungrouped"
        );
        let insider_sees = gather_ids(app, &ctx(insider, &site), None, &n.marker, 50).await;
        assert_eq!(
            insider_sees,
            BTreeSet::from([g, p, u]),
            "the member sees all"
        );
        let mut anonymous = UserContext::anonymous();
        anonymous.permissions = vec!["access content".to_string()];
        let anon_sees = gather_ids(app, &anonymous, Some(&n.doc), &n.marker, 50).await;
        assert_eq!(
            anon_sees,
            BTreeSet::from([u]),
            "anonymous sees only ungrouped"
        );
    });
}

#[test]
fn bypass_group_access_sees_private_content() {
    run_test(async {
        COUNTED.hold_shared().await;
        let app = shared_app().await;
        let n = names("byp");
        let users = setup(app, &n).await;
        let groups = app.state.groups();
        groups.save_type(&private_type(&n)).await.expect("type");

        let perms = ["access content", "bypass group access"];
        let (bypass, cookies) = user(app, &users, "b298-bypass", &perms).await;
        let creator = UserContext::administrator(Uuid::nil(), vec![]);
        let g = groups
            .create_group(&n.group, &format!("{} team", n.marker), 1, &creator)
            .await
            .expect("group")
            .id;
        let p = make_item(app, &n.doc, format!("{} grouped", n.marker), 1).await;
        groups.add_content(g, p).await.expect("add content");

        for id in [g, p] {
            assert_eq!(
                get_status(app, &format!("/item/{id}"), &cookies, "b298-bypass").await,
                StatusCode::OK
            );
        }
        let sees = gather_ids(app, &ctx(bypass, &perms), None, &n.marker, 50).await;
        assert_eq!(sees, BTreeSet::from([g, p]));
        assert!(
            groups
                .access_predicate("view", &ctx(bypass, &perms), None)
                .await
                .unwrap()
                .is_none(),
            "no predicate at all for a bypassing viewer"
        );
    });
}

#[test]
fn max_members_refuses_the_member_past_the_limit() {
    run_test(async {
        COUNTED.hold_shared().await;
        let app = shared_app().await;
        let n = names("max");
        let users = setup(app, &n).await;
        let groups = app.state.groups();
        let mut t = private_type(&n);
        t.max_members = Some(2);
        groups.save_type(&t).await.expect("type");

        let (owner, _) = user(app, &users, "b298-owner", &[]).await;
        let (a, _) = user(app, &users, "b298-a", &[]).await;
        let (b, _) = user(app, &users, "b298-b", &[]).await;
        let creator = UserContext::administrator(owner, vec![]);
        let g = groups
            .create_group(&n.group, &format!("{} team", n.marker), 1, &creator)
            .await
            .expect("group")
            .id;
        groups
            .add_member(g, a, MemberState::Active)
            .await
            .expect("second member");
        let refused = groups
            .add_member(g, b, MemberState::Active)
            .await
            .unwrap_err();
        assert_eq!(
            refused.downcast_ref::<GroupError>(),
            Some(&GroupError::MemberLimit(2))
        );
        // A pending request does not count against the limit, nor does it let
        // the user in.
        groups
            .add_member(g, b, MemberState::Pending)
            .await
            .expect("pending");
        let stats = groups.stats(g).await.unwrap().unwrap();
        assert_eq!(stats.member_count, 2);
        let refused = groups
            .add_member(g, b, MemberState::Active)
            .await
            .unwrap_err();
        assert!(refused.downcast_ref::<GroupError>().is_some());

        assert!(groups.remove_member(g, a).await.unwrap());
        groups
            .add_member(g, b, MemberState::Active)
            .await
            .expect("room again");
        assert_eq!(groups.stats(g).await.unwrap().unwrap().member_count, 2);
        assert_eq!(
            groups
                .add_member(g, Uuid::nil(), MemberState::Active)
                .await
                .unwrap_err()
                .downcast_ref::<GroupError>(),
            Some(&GroupError::AnonymousMember)
        );
    });
}

#[test]
fn adding_and_removing_content_never_resaves_the_item() {
    run_test(async {
        COUNTED.hold_shared().await;
        let app = shared_app().await;
        let n = names("save");
        let _users = setup(app, &n).await;
        let groups = app.state.groups();
        groups.save_type(&private_type(&n)).await.expect("type");
        let creator = UserContext::administrator(Uuid::nil(), vec![]);
        let g = groups
            .create_group(&n.group, &format!("{} one", n.marker), 1, &creator)
            .await
            .expect("group")
            .id;
        let g2 = groups
            .create_group(&n.group, &format!("{} two", n.marker), 1, &creator)
            .await
            .expect("group")
            .id;
        let p = make_item(app, &n.doc, format!("{} item", n.marker), 1).await;

        let state = |app: &'static common::TestApp| async move {
            let item = Item::find_by_id(&app.db, p).await.unwrap().unwrap();
            let revisions: i64 =
                sqlx::query_scalar("SELECT COUNT(*) FROM item_revision WHERE item_id = $1")
                    .bind(p)
                    .fetch_one(&app.db)
                    .await
                    .unwrap();
            (item.changed, item.current_revision_id, revisions)
        };
        let before = state(app).await;

        groups.add_content(g, p).await.expect("add");
        assert_eq!(state(app).await, before, "adding re-saved the item");
        assert_eq!(groups.stats(g).await.unwrap().unwrap().content_count, 1);
        // Cardinality 1: the item is in one group of this type already.
        let refused = groups.add_content(g2, p).await.unwrap_err();
        assert_eq!(
            refused.downcast_ref::<GroupError>(),
            Some(&GroupError::Cardinality(1))
        );
        // Adding again is a no-op.
        groups.add_content(g, p).await.expect("add again");
        assert_eq!(groups.stats(g).await.unwrap().unwrap().content_count, 1);

        assert!(groups.remove_content(g, p).await.unwrap());
        assert_eq!(state(app).await, before, "removing re-saved the item");
        assert_eq!(groups.stats(g).await.unwrap().unwrap().content_count, 0);
        assert!(!groups.remove_content(g, p).await.unwrap());

        // Deleting a grouped item takes it out of its group and its count.
        groups.add_content(g, p).await.expect("add");
        app.state.items().delete(p, &creator).await.expect("delete");
        assert_eq!(groups.stats(g).await.unwrap().unwrap().content_count, 0);
        assert!(groups.groups_of_item(p).await.unwrap().is_empty());
    });
}

/// The Gather SQL of a site with no group types, as a string: what it was
/// before groups existed.
#[test]
fn a_site_with_no_group_types_runs_the_same_gather_sql() {
    let definition = QueryDefinition {
        base_table: "item".to_string(),
        item_type: Some("conference".to_string()),
        stage_aware: true,
        ..Default::default()
    };
    let mut viewer = UserContext::anonymous();
    viewer.permissions = vec!["access content".to_string()];
    let before = GatherQueryBuilder::new(definition.clone(), LIVE_STAGE_ID)
        .with_viewer(Some(viewer.clone()))
        .build(1, 10);
    let none = GroupTypeSet::default();
    let types = vec!["conference".to_string()];
    let predicate = none.predicate_expr_for("view", &viewer, Some(&types));
    assert!(none.predicate_for("view", &viewer, Some(&types)).is_none());
    assert!(predicate.is_none());
    let after = GatherQueryBuilder::new(definition, LIVE_STAGE_ID)
        .with_viewer(Some(viewer))
        .with_group_predicate(predicate)
        .build(1, 10);
    assert_eq!(after, before);
    assert_eq!(
        after,
        "SELECT \"item\".*, \"item\".\"kind\" AS \"_access_kind\" FROM \"item\" WHERE \"item\".\"status\" = 1 AND \"item\".\"stage_id\" = \
         '0193a5a0-0000-7000-8000-000000000001' AND (item.kind = 0) AND \"item\".\"type\" = 'conference' \
         ORDER BY \"item\".\"id\" ASC LIMIT 10 OFFSET 0"
    );
}

/// Counts `sqlx::query` events: one per statement sqlx runs.
struct QueryCounter(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for QueryCounter {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if event.metadata().target() == "sqlx::query" {
            self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    }
}

/// Held alone by the test that counts a gather's statements, and shared by
/// every other test here: a group type or item the other copy of this target
/// saves between the warm gather and the counted one moves a cache generation,
/// and the counted one reloads what it moved.
static COUNTED: common::SiteLock = common::SiteLock::new("group_test_counts");

async fn gather_queries(
    app: &common::TestApp,
    viewer: &UserContext,
    doc: &str,
    marker: &str,
) -> (usize, usize) {
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;

    common::scoped_subscribers_see_every_callsite();
    // Warm the caches (group types, content type) first.
    let rows = gather_ids(app, viewer, Some(doc), marker, 50).await.len();
    let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let subscriber = tracing_subscriber::registry().with(QueryCounter(count.clone()));
    let again = gather_ids(app, viewer, Some(doc), marker, 50)
        .with_subscriber(subscriber)
        .await
        .len();
    assert_eq!(rows, again);
    (rows, count.load(std::sync::atomic::Ordering::SeqCst))
}

#[test]
fn fifty_grouped_items_cost_the_same_queries_as_fifty_ungrouped() {
    run_test(async {
        COUNTED.hold().await;
        let app = shared_app().await;
        let n = names("qc");
        let _users = setup(app, &n).await;
        let groups = app.state.groups();
        let mut t = GroupType::new(&n.group, "Public club", GroupVisibility::Public);
        t.content_types = vec![GroupContentType {
            item_type: n.doc.clone(),
            cardinality: 1,
        }];
        t.roles = vec![role(
            "visitor",
            RoleScope::Outsider,
            &[ANON, AUTH],
            &["view group", "view content"],
        )];
        groups.save_type(&t).await.expect("type");
        let creator = UserContext::administrator(Uuid::nil(), vec![]);
        let g = groups
            .create_group(&n.group, &format!("{} club", n.marker), 1, &creator)
            .await
            .expect("group")
            .id;
        let grouped = format!("{}grouped", n.marker);
        let ungrouped = format!("{}loose", n.marker);
        for i in 0..50 {
            let id = make_item(app, &n.doc, format!("{grouped} {i}"), 1).await;
            groups.add_content(g, id).await.expect("add");
            make_item(app, &n.doc, format!("{ungrouped} {i}"), 1).await;
        }

        let viewer = ctx(Uuid::now_v7(), &["access content"]);
        let (rows_g, queries_g) = gather_queries(app, &viewer, &n.doc, &grouped).await;
        let (rows_u, queries_u) = gather_queries(app, &viewer, &n.doc, &ungrouped).await;
        eprintln!(
            "gather query count: 50 grouped items {queries_g} queries, 50 ungrouped {queries_u}"
        );
        assert_eq!((rows_g, rows_u), (50, 50), "both listings show all 50");
        assert!(queries_g > 0, "the counter must see the statements");
        assert_eq!(queries_g, queries_u);
    });
}

/// What a test needs from the access count scan Gather runs: the statement
/// and how many rows it returned.
#[derive(Default)]
struct ScanRows(std::sync::Arc<std::sync::Mutex<Vec<(String, u64)>>>);

struct ScanVisitor {
    statement: String,
    rows: u64,
}

impl tracing::field::Visit for ScanVisitor {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "db.statement" {
            self.statement = value.to_string();
        }
    }
    fn record_u64(&mut self, field: &tracing::field::Field, value: u64) {
        if field.name() == "rows_returned" {
            self.rows = value;
        }
    }
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "db.statement" {
            self.statement = format!("{value:?}");
        }
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for ScanRows {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if event.metadata().target() != "sqlx::query" {
            return;
        }
        let mut v = ScanVisitor {
            statement: String::new(),
            rows: 0,
        };
        event.record(&mut v);
        self.0.lock().unwrap().push((v.statement, v.rows));
    }
}

#[test]
fn gather_never_fetches_a_grouped_row_the_viewer_may_not_see() {
    run_test(async {
        COUNTED.hold_shared().await;
        use tracing::instrument::WithSubscriber;
        use tracing_subscriber::layer::SubscriberExt;

        let app = scanning_app().await;
        let n = names("scan");
        let _users = setup(app, &n).await;
        let groups = app.state.groups();
        groups.save_type(&private_type(&n)).await.expect("type");
        let creator = UserContext::administrator(Uuid::nil(), vec![]);
        let g = groups
            .create_group(&n.group, &format!("{} team", n.marker), 1, &creator)
            .await
            .expect("group")
            .id;
        let mut loose = BTreeSet::new();
        for i in 0..4 {
            let id = make_item(app, &n.doc, format!("{} hidden {i}", n.marker), 1).await;
            groups.add_content(g, id).await.expect("add");
        }
        for i in 0..3 {
            loose.insert(make_item(app, &n.doc, format!("{} loose {i}", n.marker), 1).await);
        }

        let outsider = ctx(Uuid::now_v7(), &["access content"]);
        // Warm the caches first, so the scan below is the only one counted.
        assert_eq!(
            gather_ids(app, &outsider, Some(&n.doc), &n.marker, 10).await,
            loose
        );
        common::scoped_subscribers_see_every_callsite();
        let seen = ScanRows::default();
        let events = seen.0.clone();
        let subscriber = tracing_subscriber::registry().with(seen);
        let got = gather_ids(app, &outsider, Some(&n.doc), &n.marker, 10)
            .with_subscriber(subscriber)
            .await;
        assert_eq!(got, loose, "the outsider sees the three loose items");
        let events = events.lock().unwrap();
        let scans: Vec<u64> = events
            .iter()
            .filter(|(sql, _)| sql.contains("jsonb_build_object('id'"))
            .map(|(_, rows)| *rows)
            .collect();
        // The access count scan reads every candidate the query returns: with
        // the group rule in its SQL, the four hidden items are never among
        // them, so the post fetch pass drops nothing for group reasons.
        assert_eq!(scans, vec![3], "one scan, returning only the visible rows");
    });
}

#[test]
fn an_anonymous_visitor_a_group_grants_drafts_sees_them_in_gather_too() {
    run_test(async {
        COUNTED.hold_shared().await;
        let app = shared_app().await;
        let n = names("anon");
        let _users = setup(app, &n).await;
        let groups = app.state.groups();
        let mut t = GroupType::new(&n.group, "Open club", GroupVisibility::Public);
        t.content_types = vec![GroupContentType {
            item_type: n.doc.clone(),
            cardinality: 1,
        }];
        t.roles = vec![role(
            "visitor",
            RoleScope::Outsider,
            &[ANON],
            &["view group", "view content", "view unpublished content"],
        )];
        groups.save_type(&t).await.expect("type");
        let creator = UserContext::administrator(Uuid::nil(), vec![]);
        let g = groups
            .create_group(&n.group, &format!("{} club", n.marker), 1, &creator)
            .await
            .expect("group")
            .id;
        let draft = make_item(app, &n.doc, format!("{} grouped draft", n.marker), 0).await;
        groups.add_content(g, draft).await.expect("add");
        // An ungrouped draft stays hidden: site access decides it.
        make_item(app, &n.doc, format!("{} loose draft", n.marker), 0).await;
        let published = make_item(app, &n.doc, format!("{} loose", n.marker), 1).await;

        let mut anonymous = UserContext::anonymous();
        anonymous.permissions = vec!["access content".to_string()];
        let item = Item::find_by_id(&app.db, draft).await.unwrap().unwrap();
        assert!(
            app.state
                .items()
                .check_access(&item, "view", &anonymous)
                .await
                .unwrap(),
            "the item check allows the grouped draft"
        );
        let got = gather_ids(app, &anonymous, Some(&n.doc), &n.marker, 10).await;
        assert_eq!(
            got,
            [draft, published].into_iter().collect(),
            "Gather shows what the item check allows"
        );
    });
}

/// Write `t`'s config straight to storage, past `save_type`'s checks, as an
/// older or hand edited row would hold it, and reload the copy.
async fn store_raw(app: &common::TestApp, t: &GroupType) {
    let mut config = serde_json::to_value(t).unwrap();
    let obj = config.as_object_mut().unwrap();
    obj.remove("machine_name");
    obj.remove("label");
    sqlx::query("UPDATE group_type SET config = $2 WHERE machine_name = $1")
        .bind(&t.machine_name)
        .bind(&config)
        .execute(&app.db)
        .await
        .expect("store config");
    app.state
        .items()
        .group_rules()
        .reload()
        .await
        .expect("reload");
}

fn with_editor(n: &Names) -> GroupType {
    let mut t = private_type(n);
    t.roles.push(role(
        "editor",
        RoleScope::Individual,
        &[],
        &["view content"],
    ));
    t.creator_roles = vec!["editor".to_string()];
    t
}

#[test]
fn a_group_whose_creator_membership_fails_is_not_created() {
    run_test(async {
        COUNTED.hold_shared().await;
        let app = shared_app().await;
        let n = names("atom");
        let users = setup(app, &n).await;
        let groups = app.state.groups();
        let mut t = with_editor(&n);
        groups.save_type(&t).await.expect("type");
        // A creator role too long for its column: the membership write fails.
        let long = format!("e{}", "x".repeat(70));
        t.roles.push(role(&long, RoleScope::Individual, &[], &[]));
        t.creator_roles = vec![long];
        store_raw(app, &t).await;

        let (creator, _) = user(app, &users, "b298-atom", &["access content"]).await;
        let creator = UserContext::administrator(creator, vec![]).with_roles(vec![AUTH.into()]);
        let title = format!("{} failed group", n.marker);
        assert!(
            groups
                .create_group(&n.group, &title, 1, &creator)
                .await
                .is_err()
        );
        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM item WHERE title = $1) \
             + (SELECT COUNT(*) FROM item_revision WHERE title = $1)",
        )
        .bind(&title)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(left, 0, "the item went with the failed membership");
    });
}

#[test]
fn a_creator_role_stored_twice_is_assigned_once() {
    run_test(async {
        COUNTED.hold_shared().await;
        let app = shared_app().await;
        let n = names("dup");
        let users = setup(app, &n).await;
        let groups = app.state.groups();
        let mut t = with_editor(&n);
        groups.save_type(&t).await.expect("type");
        t.creator_roles = vec!["editor".to_string(), "editor".to_string()];
        assert!(
            groups.save_type(&t).await.is_err(),
            "saving it twice is refused"
        );
        store_raw(app, &t).await;

        let (id, _) = user(app, &users, "b298-dup", &["access content"]).await;
        let creator = UserContext::administrator(id, vec![]).with_roles(vec![AUTH.into()]);
        let g = groups
            .create_group(&n.group, &format!("{} team", n.marker), 1, &creator)
            .await
            .expect("group")
            .id;
        assert_eq!(
            groups.individual_roles(g, id).await.unwrap(),
            vec!["editor"]
        );
    });
}

#[test]
fn counts_follow_every_change_and_a_deleted_pending_user_moves_last_activity() {
    run_test(async {
        COUNTED.hold_shared().await;
        let app = shared_app().await;
        let n = names("stat");
        let users = setup(app, &n).await;
        let groups = app.state.groups();
        groups.save_type(&private_type(&n)).await.expect("type");
        let (owner, _) = user(app, &users, "b298-stat-o", &["access content"]).await;
        let creator = UserContext::administrator(owner, vec![]).with_roles(vec![AUTH.into()]);
        let g = groups
            .create_group(&n.group, &format!("{} team", n.marker), 1, &creator)
            .await
            .expect("group")
            .id;
        let (a, _) = user(app, &users, "b298-stat-a", &["access content"]).await;
        let (b, _) = user(app, &users, "b298-stat-b", &["access content"]).await;
        let doc = make_item(app, &n.doc, format!("{} doc", n.marker), 1).await;

        let counts = || async {
            let s = groups.stats(g).await.unwrap().unwrap();
            let truth: (i64, i64) = sqlx::query_as(
                "SELECT COUNT(*) FILTER (WHERE kind = 'member' AND state = 'active'), \
                        COUNT(*) FILTER (WHERE kind = 'content') \
                 FROM group_relationship WHERE group_id = $1",
            )
            .bind(g)
            .fetch_one(&app.db)
            .await
            .unwrap();
            assert_eq!(
                (i64::from(s.member_count), i64::from(s.content_count)),
                truth,
                "the counts match the relationships"
            );
            (s.member_count, s.content_count, s.last_activity)
        };
        assert_eq!(counts().await.0, 1, "the creator");
        groups.add_member(g, a, MemberState::Active).await.unwrap();
        groups.add_member(g, b, MemberState::Pending).await.unwrap();
        assert_eq!(counts().await.0, 2);
        groups.add_member(g, b, MemberState::Active).await.unwrap();
        assert_eq!(counts().await.0, 3);
        groups.add_member(g, b, MemberState::Invited).await.unwrap();
        assert_eq!(counts().await.0, 2);
        groups.add_content(g, doc).await.unwrap();
        assert_eq!(counts().await.1, 1);
        groups.remove_member(g, a).await.unwrap();
        assert_eq!(counts().await.0, 1);

        // Deleting the invited user's account: the count stays, the last
        // activity moves.
        sqlx::query("UPDATE group_stats SET last_activity = 0 WHERE group_id = $1")
            .bind(g)
            .execute(&app.db)
            .await
            .unwrap();
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(b)
            .execute(&app.db)
            .await
            .unwrap();
        let (members, content, last) = counts().await;
        assert_eq!((members, content), (1, 1));
        assert!(last > 0, "the deleted invited user's leaving is activity");
        groups.remove_content(g, doc).await.unwrap();
        assert_eq!(counts().await.1, 0);
    });
}

#[test]
fn a_content_type_dropped_while_an_item_is_being_added_refuses_the_item() {
    run_test(async {
        COUNTED.hold_shared().await;
        let app = shared_app().await;
        let n = names("race");
        let _users = setup(app, &n).await;
        let groups = app.state.groups();
        let t = private_type(&n);
        groups.save_type(&t).await.expect("type");
        let creator = UserContext::administrator(Uuid::nil(), vec![]);
        let g = groups
            .create_group(&n.group, &format!("{} team", n.marker), 1, &creator)
            .await
            .expect("group")
            .id;
        let doc = make_item(app, &n.doc, format!("{} doc", n.marker), 1).await;

        // A type edit in flight: it holds the stored type and drops the
        // content type, as `save_type` does inside its transaction.
        let mut edit = app.db.begin().await.unwrap();
        sqlx::query("SELECT 1 FROM group_type WHERE machine_name = $1 FOR UPDATE")
            .bind(&n.group)
            .execute(&mut *edit)
            .await
            .unwrap();
        let mut dropped = t.clone();
        dropped.content_types.clear();
        let mut config = serde_json::to_value(&dropped).unwrap();
        config.as_object_mut().unwrap().remove("machine_name");
        config.as_object_mut().unwrap().remove("label");
        sqlx::query("UPDATE group_type SET config = $2 WHERE machine_name = $1")
            .bind(&n.group)
            .bind(&config)
            .execute(&mut *edit)
            .await
            .unwrap();

        // The addition starts while the edit is open, from a copy of the
        // types that still lists the content type.
        let add = tokio::spawn(async move { app.state.groups().add_content(g, doc).await });
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        edit.commit().await.unwrap();
        let added = add.await.unwrap();
        let err = added.expect_err("the item's type is no longer listed");
        assert!(matches!(
            err.downcast_ref::<GroupError>(),
            Some(GroupError::ContentTypeNotAllowed { .. })
        ));
        assert!(groups.groups_of_item(doc).await.unwrap().is_empty());
        // Put the stored type back as this server's copy holds it.
        groups.save_type(&dropped).await.expect("save the edit");
    });
}

#[test]
fn a_member_who_is_not_a_user_is_refused() {
    run_test(async {
        COUNTED.hold_shared().await;
        let app = shared_app().await;
        let n = names("ghost");
        let users = setup(app, &n).await;
        let groups = app.state.groups();
        groups.save_type(&private_type(&n)).await.expect("type");
        let (owner, _) = user(app, &users, "b298-ghost-o", &["access content"]).await;
        let creator = UserContext::administrator(owner, vec![]).with_roles(vec![AUTH.into()]);
        let g = groups
            .create_group(&n.group, &format!("{} team", n.marker), 1, &creator)
            .await
            .expect("group")
            .id;
        let before = groups.stats(g).await.unwrap().unwrap().member_count;

        // An id with no users row: nothing could ever delete its membership.
        let ghost = Uuid::now_v7();
        for state in [MemberState::Active, MemberState::Pending] {
            let err = groups
                .add_member(g, ghost, state)
                .await
                .expect_err("a member must be a user");
            assert!(
                err.downcast_ref::<GroupError>().is_some(),
                "a group error, not a database one: {err:#}"
            );
            assert_eq!(err.to_string(), format!("user {ghost} does not exist"));
        }
        let rows: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM group_relationship WHERE target_id = $1 \
             OR (group_id = $2 AND kind = 'member' AND target_id <> $3)",
        )
        .bind(ghost)
        .bind(g)
        .bind(owner)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(rows, 0, "no membership row was written");
        assert_eq!(
            groups.stats(g).await.unwrap().unwrap().member_count,
            before,
            "the member count did not move"
        );
    });
}

#[test]
fn a_full_group_refuses_an_unknown_user_as_unknown() {
    run_test(async {
        COUNTED.hold_shared().await;
        let app = shared_app().await;
        let n = names("ghostfull");
        let users = setup(app, &n).await;
        let groups = app.state.groups();
        let mut t = private_type(&n);
        t.max_members = Some(1);
        groups.save_type(&t).await.expect("type");
        let (owner, _) = user(app, &users, "b298-ghostfull-o", &["access content"]).await;
        let creator = UserContext::administrator(owner, vec![]).with_roles(vec![AUTH.into()]);
        let g = groups
            .create_group(&n.group, &format!("{} team", n.marker), 1, &creator)
            .await
            .expect("group")
            .id;
        assert_eq!(groups.stats(g).await.unwrap().unwrap().member_count, 1);

        // The group is full, and the id is no user: the answer is the one that
        // is true whatever the limit.
        let ghost = Uuid::now_v7();
        let err = groups
            .add_member(g, ghost, MemberState::Active)
            .await
            .expect_err("a member must be a user");
        assert_eq!(
            err.downcast_ref::<GroupError>(),
            Some(&GroupError::NoUser(ghost))
        );
        assert_eq!(groups.stats(g).await.unwrap().unwrap().member_count, 1);
    });
}

#[test]
fn a_membership_left_for_a_missing_user_is_never_confirmed_or_promoted() {
    run_test(async {
        COUNTED.hold_shared().await;
        let app = shared_app().await;
        let n = names("ghostold");
        let users = setup(app, &n).await;
        let groups = app.state.groups();
        groups.save_type(&private_type(&n)).await.expect("type");
        let (owner, _) = user(app, &users, "b298-ghostold-o", &["access content"]).await;
        let creator = UserContext::administrator(owner, vec![]).with_roles(vec![AUTH.into()]);
        let g = groups
            .create_group(&n.group, &format!("{} team", n.marker), 1, &creator)
            .await
            .expect("group")
            .id;
        // A pending membership for an id with no users row, as a site could
        // hold from before members had to be users. It goes with the group.
        let ghost = Uuid::now_v7();
        sqlx::query(
            "INSERT INTO group_relationship \
             (id, group_id, kind, target_type, target_id, state, created) \
             VALUES ($1, $2, 'member', 'user', $3, 'pending', 0)",
        )
        .bind(Uuid::now_v7())
        .bind(g)
        .bind(ghost)
        .execute(&app.db)
        .await
        .unwrap();
        let before = groups.stats(g).await.unwrap().unwrap().member_count;

        for state in [MemberState::Pending, MemberState::Active] {
            let err = groups
                .add_member(g, ghost, state)
                .await
                .expect_err("a member must be a user");
            assert_eq!(
                err.downcast_ref::<GroupError>(),
                Some(&GroupError::NoUser(ghost))
            );
        }
        let state: String = sqlx::query_scalar(
            "SELECT state FROM group_relationship WHERE group_id = $1 AND target_id = $2",
        )
        .bind(g)
        .bind(ghost)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(state, "pending", "the row was not promoted");
        assert_eq!(
            groups.stats(g).await.unwrap().unwrap().member_count,
            before,
            "the member count did not move"
        );
        // It can still be removed through the group.
        assert!(groups.remove_member(g, ghost).await.unwrap());
    });
}
