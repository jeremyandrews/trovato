#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Groups (B298a): the one rule source agrees with itself.
//!
//! Group access has two outputs built from the same Rust code: the item check
//! (`GroupService::decide`, which `ItemService::check_access` consults) and
//! the SQL predicate (`GroupService::access_predicate`, which Gather puts
//! inside its query). This test builds a matrix of users by items by
//! operations over three group types and asserts, for every cell:
//!
//! 1. the item check and the SQL predicate agree;
//! 2. for `view`, a real Gather query returns exactly the items
//!    `check_access` admits;
//! 3. for every grouped row the predicate lets through, the post fetch
//!    `check_access` pass agrees, so that pass drops zero rows for group
//!    reasons.
//!
//! A handful of cells are also pinned to the answer the design gives, so a
//! rule source that denied (or allowed) everything could not pass by
//! agreeing with itself.
//!
//! Written before the rule source, and not edited by the steps that
//! implement it.
//!
//! Unfrozen once, approved by the repository owner on 2026-12-02 for
//! "[B423] Group members must be real users; agreement leftover check covers
//! the matrix", for exactly two edits: the leftover test's member is a real
//! user, and the matrix's cleanup reports its failures and checks that no row
//! the matrix created is left behind.
//!
//! Requires Postgres + Redis (the shared `TestApp`).

mod common;

use common::{defer_cleanup, run_test, shared_app};
use std::collections::{BTreeSet, HashMap};
use trovato_kernel::gather::{
    DisplayFormat, FilterOperator, FilterValue, PagerConfig, PagerStyle, QueryContext,
    QueryDefinition, QueryDisplay, QueryFilter,
};
use trovato_kernel::group::{
    GroupContentType, GroupDecision, GroupRole, GroupType, GroupVisibility, MemberState, RoleScope,
};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, Item, ItemType};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const OPS: [&str; 3] = ["view", "update", "delete"];
const AUTH: &str = "authenticated user";
const ANON: &str = "anonymous user";

fn role(
    name: &str,
    scope: RoleScope,
    site_roles: &[&str],
    admin: bool,
    perms: &[&str],
) -> GroupRole {
    GroupRole {
        name: name.to_string(),
        label: name.to_string(),
        scope,
        site_roles: site_roles.iter().map(|s| s.to_string()).collect(),
        admin,
        permissions: perms.iter().map(|s| s.to_string()).collect(),
    }
}

fn display() -> QueryDisplay {
    QueryDisplay {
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
    }
}

/// Every item whose title contains `marker`, as `viewer` sees it through a
/// real Gather query.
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
            &definition,
            &display(),
            1,
            HashMap::new(),
            LIVE_STAGE_ID,
            &ctx,
        )
        .await
        .expect("gather executes");
    assert!(
        !result.access_capped,
        "the gather page is never capped here"
    );
    result
        .items
        .iter()
        .filter_map(|v| v.get("id").and_then(|i| i.as_str()))
        .map(|s| Uuid::parse_str(s).unwrap())
        .collect()
}

/// The ids among `ids` the SQL predicate for `op` and `viewer` admits, run as
/// a plain query over `item`. `None` from the rule source means no predicate:
/// every row passes.
async fn predicate_ids(
    app: &common::TestApp,
    viewer: &UserContext,
    op: &str,
    ids: &[Uuid],
) -> BTreeSet<Uuid> {
    let predicate = app
        .state
        .groups()
        .access_predicate(op, viewer, None)
        .await
        .expect("predicate builds");
    let sql = match predicate {
        Some(p) => format!("SELECT item.id FROM item WHERE item.id = ANY($1) AND ({p})"),
        None => "SELECT item.id FROM item WHERE item.id = ANY($1)".to_string(),
    };
    let rows: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
        .bind(ids)
        .fetch_all(&app.db)
        .await
        .expect("predicate query runs");
    rows.into_iter().collect()
}

async fn make_item(
    app: &common::TestApp,
    item_type: &str,
    title: String,
    author: Uuid,
    status: i16,
) -> Uuid {
    let admin = UserContext::administrator(Uuid::nil(), vec![]);
    app.state
        .items()
        .create(
            CreateItem {
                item_type: item_type.to_string(),
                title,
                author_id: author,
                status: Some(status),
                promote: Some(0),
                sticky: Some(0),
                fields: Some(serde_json::json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("B298a agreement test".to_string()),
            },
            &admin,
        )
        .await
        .expect("create item")
        .id
}

/// A real `users` row, deleted at cleanup (with the items it authored),
/// because `item.author_id` references `users`.
async fn real_user(app: &common::TestApp) -> Uuid {
    let id = Uuid::now_v7();
    let name = format!("b298u{}", id.simple());
    sqlx::query("INSERT INTO users (id, name, pass, mail) VALUES ($1, $2, '', $3)")
        .bind(id)
        .bind(&name)
        .bind(format!("{name}@example.invalid"))
        .execute(&app.db)
        .await
        .expect("insert user");
    let db = app.db.clone();
    defer_cleanup(move || async move {
        sqlx::query("DELETE FROM item WHERE author_id = $1")
            .bind(id)
            .execute(&db)
            .await
            .ok();
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await
            .ok();
    });
    id
}

#[test]
fn group_rule_check_and_predicate_agree() {
    run_test(async {
        let app = shared_app().await;
        let sfx = Uuid::now_v7().simple().to_string();
        let sfx = &sfx[sfx.len() - 10..];
        let marker = format!("B298agree{sfx}");
        let doc = format!("b298doc{sfx}");
        let pub_t = format!("b298pub{sfx}");
        let priv_t = format!("b298priv{sfx}");
        let club_t = format!("b298club{sfx}");

        // Cleanup first, so a failing assert still leaves nothing behind. It
        // runs after the users' own cleanups, reports every deletion that
        // failed, and then checks that no row the matrix made is left: its
        // items (by marker and by id), its types, the groups' relationships,
        // membership roles and stats, and its users.
        let made = std::sync::Arc::new(std::sync::Mutex::new(Vec::<Uuid>::new()));
        {
            let db = app.db.clone();
            let (marker, types, made) = (
                marker.clone(),
                vec![doc.clone(), pub_t.clone(), priv_t.clone(), club_t.clone()],
                made.clone(),
            );
            let groups = app.state.groups().clone();
            defer_cleanup(move || async move {
                let mut failed: Vec<String> = Vec::new();
                let like = format!("%{marker}%");
                let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE title LIKE $1")
                    .bind(&like)
                    .fetch_all(&db)
                    .await
                    .unwrap_or_else(|e| {
                        failed.push(format!("find items: {e}"));
                        Vec::new()
                    });
                for t in &types[1..] {
                    if let Err(e) = groups.delete_type(t).await {
                        failed.push(format!("delete group type {t}: {e:#}"));
                    }
                }
                if let Err(e) = sqlx::query(
                    "DELETE FROM group_relationship WHERE group_id = ANY($1) \
                     OR (target_type = 'item' AND target_id = ANY($1))",
                )
                .bind(&ids)
                .execute(&db)
                .await
                {
                    failed.push(format!("delete relationships: {e}"));
                }
                if let Err(e) = sqlx::query("DELETE FROM item WHERE id = ANY($1)")
                    .bind(&ids)
                    .execute(&db)
                    .await
                {
                    failed.push(format!("delete items: {e}"));
                }
                for t in &types {
                    if let Err(e) = ItemType::delete(&db, t).await {
                        failed.push(format!("delete item type {t}: {e:#}"));
                    }
                }

                // Nothing the matrix made is left behind.
                let mut made: Vec<Uuid> = made.lock().unwrap().clone();
                made.extend(&ids);
                let left: Result<Vec<(String, i64)>, sqlx::Error> = sqlx::query_as(
                    "SELECT 'item', COUNT(*) FROM item \
                       WHERE title LIKE $1 OR id = ANY($2) OR type = ANY($3) \
                     UNION ALL SELECT 'item_type', COUNT(*) FROM item_type WHERE type = ANY($3) \
                     UNION ALL SELECT 'group_type', COUNT(*) FROM group_type \
                       WHERE machine_name = ANY($3) \
                     UNION ALL SELECT 'group_relationship', COUNT(*) FROM group_relationship \
                       WHERE group_id = ANY($2) OR target_id = ANY($2) \
                     UNION ALL SELECT 'group_membership_role', COUNT(*) \
                       FROM group_membership_role r \
                       JOIN group_relationship gr ON gr.id = r.relationship_id \
                       WHERE gr.group_id = ANY($2) OR gr.target_id = ANY($2) \
                     UNION ALL SELECT 'group_stats', COUNT(*) FROM group_stats \
                       WHERE group_id = ANY($2) \
                     UNION ALL SELECT 'users', COUNT(*) FROM users WHERE id = ANY($2)",
                )
                .bind(&like)
                .bind(&made)
                .bind(&types)
                .fetch_all(&db)
                .await;
                match left {
                    Ok(rows) => failed.extend(
                        rows.into_iter()
                            .filter(|(_, n)| *n > 0)
                            .map(|(table, n)| format!("{n} {table} rows left behind")),
                    ),
                    Err(e) => failed.push(format!("count leftovers: {e}")),
                }
                assert!(
                    failed.is_empty(),
                    "the matrix's cleanup failed:\n{}",
                    failed.join("\n")
                );
            });
        }

        app.state
            .content_types()
            .create(&doc, "B298 doc", None, serde_json::json!({ "fields": [] }))
            .await
            .expect("create doc type");

        let content = vec![GroupContentType {
            item_type: doc.clone(),
            cardinality: 2,
        }];

        // A public type that governs every operation.
        let mut pub_type = GroupType::new(&pub_t, "Public", GroupVisibility::Public);
        pub_type.content_types = content.clone();
        pub_type.roles = vec![
            role(
                "visitor",
                RoleScope::Outsider,
                &[ANON, AUTH],
                false,
                &["view group", "view content"],
            ),
            role(
                "member",
                RoleScope::Insider,
                &[AUTH],
                false,
                &[
                    "view group",
                    "view content",
                    "view own unpublished content",
                    "update own content",
                ],
            ),
            role(
                "editor",
                RoleScope::Individual,
                &[],
                false,
                &[
                    "view unpublished content",
                    "update any content",
                    "delete any content",
                ],
            ),
        ];
        // A private type: its outsider role is ignored whatever it grants.
        let mut priv_type = GroupType::new(&priv_t, "Private", GroupVisibility::Private);
        priv_type.content_types = content.clone();
        priv_type.roles = vec![
            role(
                "visitor",
                RoleScope::Outsider,
                &[ANON, AUTH],
                false,
                &["view group", "view content"],
            ),
            role(
                "member",
                RoleScope::Insider,
                &[AUTH],
                false,
                &[
                    "view group",
                    "view content",
                    "view own unpublished content",
                    "update own content",
                    "delete own content",
                ],
            ),
            role(
                "editor",
                RoleScope::Individual,
                &[],
                false,
                &["view unpublished content", "update any content"],
            ),
            role("manager", RoleScope::Individual, &[], true, &[]),
        ];
        // A public type that governs view only: update and delete fall back
        // to site access.
        let mut club_type = GroupType::new(&club_t, "Club", GroupVisibility::Public);
        club_type.content_types = content.clone();
        club_type.governs = vec!["view".to_string()];
        club_type.roles = vec![
            role(
                "visitor",
                RoleScope::Outsider,
                &[ANON, AUTH],
                false,
                &["view group"],
            ),
            role(
                "member",
                RoleScope::Insider,
                &[AUTH],
                false,
                &["view group", "view content", "view unpublished content"],
            ),
        ];
        for t in [&pub_type, &priv_type, &club_type] {
            app.state
                .groups()
                .save_type(t)
                .await
                .expect("save group type");
        }

        // Users.
        let site = |extra: &[&str]| {
            let mut p = vec![
                "access content".to_string(),
                "update any content".to_string(),
            ];
            p.extend(extra.iter().map(|s| s.to_string()));
            p
        };
        let auth = |id: Uuid, perms: Vec<String>| {
            UserContext::authenticated(id, perms).with_roles(vec![AUTH.to_string()])
        };
        let mut anonymous = UserContext::anonymous();
        anonymous.permissions = vec!["access content".to_string()];
        let admin = UserContext::administrator(Uuid::now_v7(), vec![]);
        let bypass = UserContext::authenticated(
            Uuid::now_v7(),
            vec![
                "access content".to_string(),
                "bypass group access".to_string(),
            ],
        )
        .with_roles(vec![AUTH.to_string()]);
        let outsider = auth(real_user(app).await, site(&[]));
        let insider = auth(real_user(app).await, site(&[]));
        let individual = auth(real_user(app).await, site(&[]));
        let pending = auth(real_user(app).await, site(&[]));
        let users: Vec<(&str, &UserContext)> = vec![
            ("anonymous", &anonymous),
            ("admin", &admin),
            ("bypass", &bypass),
            ("outsider", &outsider),
            ("insider", &insider),
            ("individual", &individual),
            ("pending", &pending),
        ];

        // Groups, created by someone outside the matrix.
        let creator = UserContext::administrator(real_user(app).await, vec![]);
        made.lock().unwrap().extend([
            outsider.id,
            insider.id,
            individual.id,
            pending.id,
            creator.id,
        ]);
        let groups = app.state.groups();
        let ga = groups
            .create_group(&pub_t, &format!("{marker} group A"), 1, &creator)
            .await
            .expect("create group A")
            .id;
        let gb = groups
            .create_group(&priv_t, &format!("{marker} group B"), 1, &creator)
            .await
            .expect("create group B")
            .id;
        let gc = groups
            .create_group(&club_t, &format!("{marker} group C"), 1, &creator)
            .await
            .expect("create group C")
            .id;

        // Items.
        let nobody = Uuid::nil();
        let t = |n: &str| format!("{marker} {n}");
        let i0 = make_item(app, &doc, t("ungrouped published"), nobody, 1).await;
        let i1 = make_item(app, &doc, t("ungrouped draft"), nobody, 0).await;
        let i5 = make_item(app, &doc, t("A published"), nobody, 1).await;
        let i6 = make_item(app, &doc, t("A draft"), nobody, 0).await;
        let i7 = make_item(app, &doc, t("B published"), nobody, 1).await;
        let i8 = make_item(app, &doc, t("B draft by insider"), insider.id, 0).await;
        let i9 = make_item(app, &doc, t("A and B published"), nobody, 1).await;
        let i10 = make_item(app, &doc, t("C published"), nobody, 1).await;
        let i11 = make_item(app, &doc, t("B published by individual"), individual.id, 1).await;
        for (g, i) in [
            (ga, i5),
            (ga, i6),
            (gb, i7),
            (gb, i8),
            (ga, i9),
            (gb, i9),
            (gc, i10),
            (gb, i11),
        ] {
            groups.add_content(g, i).await.expect("add content");
        }
        let items: Vec<(&str, Uuid)> = vec![
            ("i0 ungrouped published", i0),
            ("i1 ungrouped draft", i1),
            ("i2 group A (public)", ga),
            ("i3 group B (private)", gb),
            ("i4 group C (club)", gc),
            ("i5 A published", i5),
            ("i6 A draft", i6),
            ("i7 B published", i7),
            ("i8 B draft by insider", i8),
            ("i9 A and B published", i9),
            ("i10 C published", i10),
            ("i11 B published by individual", i11),
        ];
        let all_ids: Vec<Uuid> = items.iter().map(|(_, id)| *id).collect();
        made.lock().unwrap().extend(&all_ids);

        // Memberships.
        for g in [ga, gb, gc] {
            groups
                .add_member(g, insider.id, MemberState::Active)
                .await
                .expect("insider joins");
        }
        groups
            .add_member(gb, individual.id, MemberState::Active)
            .await
            .expect("individual joins B");
        groups
            .set_individual_roles(gb, individual.id, &["editor".to_string()])
            .await
            .expect("individual role");
        for g in [ga, gb] {
            groups
                .add_member(g, pending.id, MemberState::Pending)
                .await
                .expect("pending member");
        }

        let mut loaded: HashMap<Uuid, Item> = HashMap::new();
        for id in &all_ids {
            loaded.insert(*id, Item::find_by_id(&app.db, *id).await.unwrap().unwrap());
        }

        // The matrix.
        let mut cells = 0usize;
        let mut check: HashMap<(&str, Uuid, &str), bool> = HashMap::new();
        let mut failures: Vec<String> = Vec::new();
        for (uname, user) in &users {
            for op in OPS {
                let sql = predicate_ids(app, user, op, &all_ids).await;
                for (iname, id) in &items {
                    cells += 1;
                    let item = &loaded[id];
                    let decision = groups.decide(item, op, user).await.expect("decide");
                    let rule_allows = decision != GroupDecision::Deny;
                    let sql_allows = sql.contains(id);
                    if rule_allows != sql_allows {
                        failures.push(format!(
                            "{uname} {op} {iname}: check {decision:?}, predicate {sql_allows}"
                        ));
                    }
                    let full = app
                        .state
                        .items()
                        .check_access(item, op, user)
                        .await
                        .expect("check_access");
                    // Grouped and governed: the group decides the whole
                    // answer, so the post fetch pass agrees with the
                    // predicate and drops nothing for group reasons.
                    if decision != GroupDecision::Ungoverned
                        && !(user.is_admin() || user.has_permission("bypass group access"))
                        && full != (decision == GroupDecision::Allow)
                    {
                        failures.push(format!(
                            "{uname} {op} {iname}: check_access {full} but group {decision:?}"
                        ));
                    }
                    check.insert((uname, *id, op), full);
                }
            }
            // A real Gather query returns exactly what check_access admits.
            let seen = gather_ids(app, user, &marker).await;
            let expected: BTreeSet<Uuid> = items
                .iter()
                .filter(|(_, id)| check[&(*uname, *id, "view")])
                .map(|(_, id)| *id)
                .collect();
            if seen != expected {
                let name = |id: &Uuid| items.iter().find(|(_, i)| i == id).map(|(n, _)| *n);
                failures.push(format!(
                    "{uname} gather: got {:?}, check_access admits {:?}",
                    seen.iter().filter_map(name).collect::<Vec<_>>(),
                    expected.iter().filter_map(name).collect::<Vec<_>>()
                ));
            }
        }
        assert!(cells >= 6 * 12 * 3, "matrix has {cells} cells");
        assert!(
            failures.is_empty(),
            "disagreements:\n{}",
            failures.join("\n")
        );

        // Pinned answers from the design.
        let pins: &[(&str, Uuid, &str, bool)] = &[
            ("outsider", gb, "view", false),
            ("outsider", i7, "view", false),
            ("insider", gb, "view", true),
            ("insider", i7, "view", true),
            ("insider", i8, "view", true),
            ("insider", i8, "delete", true),
            ("anonymous", i5, "view", true),
            ("anonymous", ga, "view", true),
            ("anonymous", gc, "view", true),
            ("anonymous", i6, "view", false),
            ("anonymous", i10, "view", false),
            ("anonymous", i7, "view", false),
            ("pending", i7, "view", false),
            ("pending", gb, "view", false),
            ("pending", i5, "view", true),
            ("individual", i7, "update", true),
            ("individual", i8, "view", true),
            ("individual", i5, "update", false),
            ("outsider", i5, "update", false),
            ("outsider", i5, "delete", false),
            ("outsider", i10, "update", true),
            ("outsider", i0, "update", true),
            ("outsider", i9, "view", true),
            ("bypass", gb, "view", true),
            ("bypass", i7, "view", true),
            ("admin", i8, "view", true),
            ("admin", i7, "delete", true),
        ];
        for (u, id, op, want) in pins {
            let got = check[&(*u, *id, *op)];
            let name = items.iter().find(|(_, i)| i == id).unwrap().0;
            assert_eq!(got, *want, "{u} {op} {name}");
        }
        eprintln!(
            "group agreement matrix: {} users x {} items x {} operations = {cells} cells over 3 group types",
            users.len(),
            items.len(),
            OPS.len()
        );
    });
}

/// The cleanup above leaves nothing: run after the matrix test in the same
/// binary would race it, so this checks a fresh, self contained group.
#[test]
fn group_agreement_fixture_leaves_nothing() {
    run_test(async {
        let app = shared_app().await;
        let sfx = Uuid::now_v7().simple().to_string();
        let sfx = &sfx[sfx.len() - 10..];
        let gt = format!("b298left{sfx}");
        let title = format!("B298left{sfx}");
        let groups = app.state.groups();
        groups
            .save_type(&GroupType::new(&gt, "Leftover", GroupVisibility::Private))
            .await
            .expect("save type");
        let creator = UserContext::administrator(real_user(app).await, vec![]);
        let g = groups
            .create_group(&gt, &title, 1, &creator)
            .await
            .expect("create group")
            .id;
        let member = real_user(app).await;
        groups
            .add_member(g, member, MemberState::Active)
            .await
            .expect("member");

        app.state
            .items()
            .delete(g, &creator)
            .await
            .expect("delete group item");
        groups.delete_type(&gt).await.expect("delete type");
        ItemType::delete(&app.db, &gt)
            .await
            .expect("delete item type");

        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM group_relationship WHERE group_id = $1 OR target_id = $2) \
             + (SELECT COUNT(*) FROM group_stats WHERE group_id = $1) \
             + (SELECT COUNT(*) FROM group_type WHERE machine_name = $3) \
             + (SELECT COUNT(*) FROM item WHERE id = $1)",
        )
        .bind(g)
        .bind(member)
        .bind(&gt)
        .fetch_one(&app.db)
        .await
        .expect("leftover count");
        assert_eq!(left, 0, "deleting a group item leaves no group rows");
    });
}

/// Groups (B298b): every surface that lists items agrees with the item check.
///
/// The same matrix as [`group_rule_check_and_predicate_agree`] (the three
/// group types, their roles, the twelve items and the memberships), with
/// real users who sign in, so the REST endpoints answer them through their
/// sessions. For every user it asserts that each surface returns exactly the
/// items `check_access` admits for `view`, within that surface's own
/// documented scope:
///
/// - Gather: everything the check admits.
/// - The Postgres search backend (`SearchService` over
///   `ItemService::search_visibility`, the statement the search pages, the
///   search API, the AI chat retrieval and the MCP tool share): everything
///   the check admits, and the reported total is that many, on a page that
///   holds them all and on a page of one.
/// - The Pagefind backend (`indexable_documents_for`, what the static index
///   and the native index are built from): the published items the check
///   admits to the anonymous visitor.
/// - `GET /api/v1/items?type=` and `GET /api/v1/items/{type}`: the published
///   items of that type the check admits (every status for an
///   administrator, as the endpoint documents), and a total of that many.
/// - `GET /api/v1/items/autocomplete`: the published items of that type the
///   check admits.
/// - `GET /sitemap.xml`, as the anonymous visitor: the published items the
///   check admits to them.
///
/// There is no plugin search host call: `search-index-enqueue` only queues
/// items for the static index, which the Pagefind cell covers.
///
/// Written before the surfaces learn group rules, and not edited by the steps
/// that implement them.
mod every_listing_surface {
    use super::*;
    use axum::body::{Body, to_bytes};
    use axum::http::{Request, StatusCode};
    use trovato_kernel::models::User;

    const PASSWORD: &str = "test-password-123";

    /// A real user who signs in: their id, session cookies and the context
    /// the server builds for them.
    struct Person {
        name: &'static str,
        cookies: String,
        ctx: UserContext,
    }

    async fn context_of(app: &common::TestApp, id: Uuid) -> UserContext {
        let user = User::find_by_id(&app.db, id)
            .await
            .expect("load user")
            .expect("user exists");
        trovato_kernel::routes::helpers::user_context_for(&app.state, &user).await
    }

    async fn signed_in(
        app: &common::TestApp,
        name: &'static str,
        perms: &[&str],
        made: &std::sync::Arc<std::sync::Mutex<Vec<Uuid>>>,
    ) -> Person {
        let (id, cookies) = common::user_holding(app, "b298b", perms).await;
        made.lock().unwrap().push(id);
        Person {
            name,
            cookies,
            ctx: context_of(app, id).await,
        }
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

    /// Every item chunk of the sitemap, joined: `/sitemap.xml` is an index of them.
    async fn sitemap(app: &common::TestApp) -> (StatusCode, String) {
        let (status, index) = get(app, "/sitemap.xml", "").await;
        let mut all = String::new();
        for path in common::sitemap_chunk_paths(&index) {
            let (chunk_status, chunk) = get(app, &path, "").await;
            assert_eq!(chunk_status, StatusCode::OK, "{path}");
            all.push_str(&chunk);
        }
        (status, all)
    }

    /// The ids in a `Page` answer, and its total.
    fn page_ids(body: &str) -> (BTreeSet<Uuid>, u64) {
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

    #[test]
    fn every_listing_surface_agrees_with_the_item_check() {
        run_test(async {
            let app = shared_app().await;
            let sfx = Uuid::now_v7().simple().to_string();
            let sfx = &sfx[sfx.len() - 10..];
            let marker = format!("B298surf{sfx}");
            let doc = format!("b298sdoc{sfx}");
            let pub_t = format!("b298spub{sfx}");
            let priv_t = format!("b298spriv{sfx}");
            let club_t = format!("b298sclub{sfx}");
            let made: std::sync::Arc<std::sync::Mutex<Vec<Uuid>>> = Default::default();

            // Cleanup first, so a failing assert still leaves nothing behind.
            let cleanup = {
                let db = app.db.clone();
                let groups = app.state.groups().clone();
                let marker = marker.clone();
                let types = vec![doc.clone(), pub_t.clone(), priv_t.clone(), club_t.clone()];
                let made = made.clone();
                move || {
                    let (db, groups, marker, types, made) = (
                        db.clone(),
                        groups.clone(),
                        marker.clone(),
                        types.clone(),
                        made.clone(),
                    );
                    async move {
                        let like = format!("%{marker}%");
                        let ids: Vec<Uuid> =
                            sqlx::query_scalar("SELECT id FROM item WHERE title LIKE $1")
                                .bind(&like)
                                .fetch_all(&db)
                                .await
                                .unwrap_or_default();
                        for t in &types[1..] {
                            let _ = groups.delete_type(t).await;
                        }
                        sqlx::query(
                            "DELETE FROM group_relationship WHERE group_id = ANY($1) \
                             OR (target_type = 'item' AND target_id = ANY($1))",
                        )
                        .bind(&ids)
                        .execute(&db)
                        .await
                        .ok();
                        sqlx::query("DELETE FROM group_stats WHERE group_id = ANY($1)")
                            .bind(&ids)
                            .execute(&db)
                            .await
                            .ok();
                        sqlx::query("DELETE FROM item WHERE id = ANY($1)")
                            .bind(&ids)
                            .execute(&db)
                            .await
                            .ok();
                        for t in &types {
                            let _ = ItemType::delete(&db, t).await;
                        }
                        let users: Vec<Uuid> = made.lock().unwrap().clone();
                        sqlx::query("DELETE FROM item WHERE author_id = ANY($1)")
                            .bind(&users)
                            .execute(&db)
                            .await
                            .ok();
                        sqlx::query(
                            "DELETE FROM group_relationship \
                             WHERE target_type = 'user' AND target_id = ANY($1)",
                        )
                        .bind(&users)
                        .execute(&db)
                        .await
                        .ok();
                        sqlx::query("DELETE FROM users WHERE id = ANY($1)")
                            .bind(&users)
                            .execute(&db)
                            .await
                            .ok();
                    }
                }
            };
            defer_cleanup(cleanup.clone());

            app.state
                .content_types()
                .create(&doc, "B298 doc", None, serde_json::json!({ "fields": [] }))
                .await
                .expect("create doc type");
            let content = vec![GroupContentType {
                item_type: doc.clone(),
                cardinality: 2,
            }];
            let mut pub_type = GroupType::new(&pub_t, "Public", GroupVisibility::Public);
            pub_type.content_types = content.clone();
            pub_type.roles = vec![
                role(
                    "visitor",
                    RoleScope::Outsider,
                    &[ANON, AUTH],
                    false,
                    &["view group", "view content"],
                ),
                role(
                    "member",
                    RoleScope::Insider,
                    &[AUTH],
                    false,
                    &[
                        "view group",
                        "view content",
                        "view own unpublished content",
                        "update own content",
                    ],
                ),
                role(
                    "editor",
                    RoleScope::Individual,
                    &[],
                    false,
                    &[
                        "view unpublished content",
                        "update any content",
                        "delete any content",
                    ],
                ),
            ];
            let mut priv_type = GroupType::new(&priv_t, "Private", GroupVisibility::Private);
            priv_type.content_types = content.clone();
            priv_type.roles = vec![
                role(
                    "visitor",
                    RoleScope::Outsider,
                    &[ANON, AUTH],
                    false,
                    &["view group", "view content"],
                ),
                role(
                    "member",
                    RoleScope::Insider,
                    &[AUTH],
                    false,
                    &[
                        "view group",
                        "view content",
                        "view own unpublished content",
                        "update own content",
                        "delete own content",
                    ],
                ),
                role(
                    "editor",
                    RoleScope::Individual,
                    &[],
                    false,
                    &["view unpublished content", "update any content"],
                ),
                role("manager", RoleScope::Individual, &[], true, &[]),
            ];
            let mut club_type = GroupType::new(&club_t, "Club", GroupVisibility::Public);
            club_type.content_types = content.clone();
            club_type.governs = vec!["view".to_string()];
            club_type.roles = vec![
                role(
                    "visitor",
                    RoleScope::Outsider,
                    &[ANON, AUTH],
                    false,
                    &["view group"],
                ),
                role(
                    "member",
                    RoleScope::Insider,
                    &[AUTH],
                    false,
                    &["view group", "view content", "view unpublished content"],
                ),
            ];
            for t in [&pub_type, &priv_type, &club_type] {
                app.state
                    .groups()
                    .save_type(t)
                    .await
                    .expect("save group type");
            }

            // Real users, signed in.
            let site = ["access content", "update any content"];
            let anonymous = Person {
                name: "anonymous",
                cookies: String::new(),
                ctx: trovato_kernel::routes::helpers::anonymous_user_context(&app.state).await,
            };
            let admin_name = common::username("b298badm");
            app.create_test_admin(&admin_name, PASSWORD, &format!("{admin_name}@example.com"))
                .await;
            let admin_id = common::user_id_of(app, &admin_name).await;
            made.lock().unwrap().push(admin_id);
            let admin = Person {
                name: "admin",
                cookies: app.login(&admin_name, PASSWORD).await,
                ctx: context_of(app, admin_id).await,
            };
            let bypass = signed_in(
                app,
                "bypass",
                &["access content", "bypass group access"],
                &made,
            )
            .await;
            let outsider = signed_in(app, "outsider", &site, &made).await;
            let insider = signed_in(app, "insider", &site, &made).await;
            let individual = signed_in(app, "individual", &site, &made).await;
            let pending = signed_in(app, "pending", &site, &made).await;
            assert!(admin.ctx.is_admin(), "the admin is a site administrator");

            let creator_id = real_user(app).await;
            let creator = UserContext::administrator(creator_id, vec![]);
            let groups = app.state.groups();
            let ga = groups
                .create_group(&pub_t, &format!("{marker} group A"), 1, &creator)
                .await
                .expect("create group A")
                .id;
            let gb = groups
                .create_group(&priv_t, &format!("{marker} group B"), 1, &creator)
                .await
                .expect("create group B")
                .id;
            let gc = groups
                .create_group(&club_t, &format!("{marker} group C"), 1, &creator)
                .await
                .expect("create group C")
                .id;

            let nobody = Uuid::nil();
            let t = |n: &str| format!("{marker} {n}");
            let i0 = make_item(app, &doc, t("ungrouped published"), nobody, 1).await;
            let i1 = make_item(app, &doc, t("ungrouped draft"), nobody, 0).await;
            let i5 = make_item(app, &doc, t("A published"), nobody, 1).await;
            let i6 = make_item(app, &doc, t("A draft"), nobody, 0).await;
            let i7 = make_item(app, &doc, t("B published"), nobody, 1).await;
            let i8 = make_item(app, &doc, t("B draft by insider"), insider.ctx.id, 0).await;
            let i9 = make_item(app, &doc, t("A and B published"), nobody, 1).await;
            let i10 = make_item(app, &doc, t("C published"), nobody, 1).await;
            let i11 = make_item(
                app,
                &doc,
                t("B published by individual"),
                individual.ctx.id,
                1,
            )
            .await;
            for (g, i) in [
                (ga, i5),
                (ga, i6),
                (gb, i7),
                (gb, i8),
                (ga, i9),
                (gb, i9),
                (gc, i10),
                (gb, i11),
            ] {
                groups.add_content(g, i).await.expect("add content");
            }
            let items: Vec<(&str, Uuid)> = vec![
                ("i0 ungrouped published", i0),
                ("i1 ungrouped draft", i1),
                ("i2 group A (public)", ga),
                ("i3 group B (private)", gb),
                ("i4 group C (club)", gc),
                ("i5 A published", i5),
                ("i6 A draft", i6),
                ("i7 B published", i7),
                ("i8 B draft by insider", i8),
                ("i9 A and B published", i9),
                ("i10 C published", i10),
                ("i11 B published by individual", i11),
            ];
            let all_ids: Vec<Uuid> = items.iter().map(|(_, id)| *id).collect();

            for g in [ga, gb, gc] {
                groups
                    .add_member(g, insider.ctx.id, MemberState::Active)
                    .await
                    .expect("insider joins");
            }
            groups
                .add_member(gb, individual.ctx.id, MemberState::Active)
                .await
                .expect("individual joins B");
            groups
                .set_individual_roles(gb, individual.ctx.id, &["editor".to_string()])
                .await
                .expect("individual role");
            for g in [ga, gb] {
                groups
                    .add_member(g, pending.ctx.id, MemberState::Pending)
                    .await
                    .expect("pending member");
            }

            let mut loaded: HashMap<Uuid, Item> = HashMap::new();
            for id in &all_ids {
                loaded.insert(*id, Item::find_by_id(&app.db, *id).await.unwrap().unwrap());
            }
            let published: BTreeSet<Uuid> = all_ids
                .iter()
                .copied()
                .filter(|id| loaded[id].status == 1)
                .collect();
            let of_type = |t: &str| -> BTreeSet<Uuid> {
                all_ids
                    .iter()
                    .copied()
                    .filter(|id| loaded[id].item_type == t)
                    .collect()
            };
            let name = |id: &Uuid| items.iter().find(|(_, i)| i == id).map(|(n, _)| *n);
            let names = |set: &BTreeSet<Uuid>| -> Vec<String> {
                set.iter().filter_map(name).map(str::to_string).collect()
            };

            let people: Vec<&Person> = vec![
                &anonymous,
                &admin,
                &bypass,
                &outsider,
                &insider,
                &individual,
                &pending,
            ];
            let type_names = [doc.clone(), pub_t.clone(), priv_t.clone(), club_t.clone()];
            let mut failures: Vec<String> = Vec::new();
            let mut cells = 0usize;
            let mut surfaces: BTreeSet<&'static str> = BTreeSet::new();
            fn compare(
                surface: &'static str,
                who: &str,
                got: &BTreeSet<Uuid>,
                want: &BTreeSet<Uuid>,
                names: &dyn Fn(&BTreeSet<Uuid>) -> Vec<String>,
                surfaces: &mut BTreeSet<&'static str>,
                failures: &mut Vec<String>,
            ) {
                surfaces.insert(surface);
                if got != want {
                    failures.push(format!(
                        "{who} {surface}: got {:?}, check_access admits {:?}",
                        names(got),
                        names(want)
                    ));
                }
            }

            for p in &people {
                let user = &p.ctx;
                let mut allowed: BTreeSet<Uuid> = BTreeSet::new();
                for id in &all_ids {
                    cells += 1;
                    if app
                        .state
                        .items()
                        .check_access(&loaded[id], "view", user)
                        .await
                        .expect("check_access")
                    {
                        allowed.insert(*id);
                    }
                }
                let allowed_published: BTreeSet<Uuid> =
                    allowed.intersection(&published).copied().collect();

                // Gather.
                let seen = gather_ids(app, user, &marker).await;
                compare(
                    "gather",
                    p.name,
                    &seen,
                    &allowed,
                    &names,
                    &mut surfaces,
                    &mut failures,
                );

                // The Postgres search backend: results and the reported total.
                let visibility = app
                    .state
                    .items()
                    .search_visibility(user, &[LIVE_STAGE_ID])
                    .await;
                let found = app
                    .state
                    .search()
                    .search_unrecorded(&marker, &visibility, 100, 0)
                    .await
                    .expect("search runs");
                let found_ids: BTreeSet<Uuid> = found.results.iter().map(|r| r.id).collect();
                compare(
                    "search",
                    p.name,
                    &found_ids,
                    &allowed,
                    &names,
                    &mut surfaces,
                    &mut failures,
                );
                if found.total != allowed.len() as i64 {
                    failures.push(format!(
                        "{} search: total {} but check_access admits {}",
                        p.name,
                        found.total,
                        allowed.len()
                    ));
                }
                let one = app
                    .state
                    .search()
                    .search_unrecorded(&marker, &visibility, 1, 0)
                    .await
                    .expect("search runs");
                if one.total != allowed.len() as i64 {
                    failures.push(format!(
                        "{} search (page of one): total {} but check_access admits {}",
                        p.name,
                        one.total,
                        allowed.len()
                    ));
                }

                // The REST lists, through the viewer's session.
                let may_list = user.is_admin() || user.has_permission("access content");
                for t in &type_names {
                    let in_type: BTreeSet<Uuid> = of_type(t);
                    let scope = if user.is_admin() {
                        &allowed
                    } else {
                        &allowed_published
                    };
                    let want: BTreeSet<Uuid> = scope.intersection(&in_type).copied().collect();
                    for path in [
                        format!("/api/v1/items?type={t}&per_page=100"),
                        format!("/api/v1/items/{t}?per_page=100"),
                    ] {
                        let (status, body) = get(app, &path, &p.cookies).await;
                        if !may_list {
                            surfaces.insert("rest list");
                            if status == StatusCode::OK {
                                failures.push(format!(
                                    "{} {path}: answered 200 without access content",
                                    p.name
                                ));
                            }
                            continue;
                        }
                        assert_eq!(status, StatusCode::OK, "{} {path}: {body}", p.name);
                        let (got, total) = page_ids(&body);
                        compare(
                            "rest list",
                            p.name,
                            &got,
                            &want,
                            &names,
                            &mut surfaces,
                            &mut failures,
                        );
                        if total != want.len() as u64 {
                            failures.push(format!(
                                "{} {path}: total {total} but check_access admits {}",
                                p.name,
                                want.len()
                            ));
                        }
                    }
                    let want_ac: BTreeSet<Uuid> =
                        allowed_published.intersection(&in_type).copied().collect();
                    let path =
                        format!("/api/v1/items/autocomplete?type={t}&q={marker}&per_page=50");
                    let (status, body) = get(app, &path, &p.cookies).await;
                    assert_eq!(status, StatusCode::OK, "{} {path}: {body}", p.name);
                    let (got, _) = page_ids(&body);
                    compare(
                        "rest autocomplete",
                        p.name,
                        &got,
                        &want_ac,
                        &names,
                        &mut surfaces,
                        &mut failures,
                    );
                }

                // The anonymous visitor's surfaces: the sitemap and the
                // Pagefind export.
                if !user.authenticated {
                    let (status, xml) = sitemap(app).await;
                    assert_eq!(status, StatusCode::OK, "sitemap served");
                    let aliases: Vec<(String, String)> = sqlx::query_as(
                        "SELECT source, alias FROM url_alias WHERE source = ANY($1)",
                    )
                    .bind(
                        all_ids
                            .iter()
                            .map(|id| format!("/item/{id}"))
                            .collect::<Vec<_>>(),
                    )
                    .fetch_all(&app.db)
                    .await
                    .expect("aliases");
                    let listed: BTreeSet<Uuid> = all_ids
                        .iter()
                        .copied()
                        .filter(|id| {
                            let source = format!("/item/{id}");
                            xml.contains(&format!("{source}</loc>"))
                                || aliases.iter().any(|(s, a)| {
                                    *s == source && xml.contains(&format!("{a}</loc>"))
                                })
                        })
                        .collect();
                    compare(
                        "sitemap",
                        p.name,
                        &listed,
                        &allowed_published,
                        &names,
                        &mut surfaces,
                        &mut failures,
                    );

                    let docs = trovato_kernel::cron::indexable_documents_for(
                        &app.db,
                        app.state.items(),
                        Some(&all_ids),
                    )
                    .await
                    .expect("pagefind documents");
                    let indexed: BTreeSet<Uuid> = docs.iter().map(|d| d.id).collect();
                    compare(
                        "pagefind",
                        p.name,
                        &indexed,
                        &allowed_published,
                        &names,
                        &mut surfaces,
                        &mut failures,
                    );
                }
            }

            assert!(
                failures.is_empty(),
                "surface disagreements:\n{}",
                failures.join("\n")
            );
            assert!(cells >= 7 * 12, "matrix has {cells} cells");
            assert_eq!(
                surfaces,
                [
                    "gather",
                    "pagefind",
                    "rest autocomplete",
                    "rest list",
                    "search",
                    "sitemap"
                ]
                .into_iter()
                .collect::<BTreeSet<_>>(),
                "every surface was checked"
            );
            eprintln!(
                "group surface agreement: {} users x {} items = {cells} view cells over 3 group types; \
                 surfaces: {:?}",
                people.len(),
                items.len(),
                surfaces
            );

            // Clean up now and prove nothing is left.
            cleanup().await;
            let users: Vec<Uuid> = made.lock().unwrap().clone();
            let left: i64 = sqlx::query_scalar(
                "SELECT (SELECT COUNT(*) FROM item WHERE title LIKE $1 OR id = ANY($2)) \
                 + (SELECT COUNT(*) FROM group_relationship \
                    WHERE group_id = ANY($2) OR target_id = ANY($2) OR target_id = ANY($3)) \
                 + (SELECT COUNT(*) FROM group_stats WHERE group_id = ANY($2)) \
                 + (SELECT COUNT(*) FROM group_type WHERE machine_name = ANY($4)) \
                 + (SELECT COUNT(*) FROM item_type WHERE type = ANY($4)) \
                 + (SELECT COUNT(*) FROM users WHERE id = ANY($3))",
            )
            .bind(format!("%{marker}%"))
            .bind(&all_ids)
            .bind(&users)
            .bind(type_names.to_vec())
            .fetch_one(&app.db)
            .await
            .expect("leftover count");
            assert_eq!(left, 0, "the surface fixture leaves nothing behind");
        });
    }
}

// ---------------------------------------------------------------------------
// Hosted tenancy part 7 (BG4k): a host mode run over two sites, added beside
// the matrix above (which is unchanged), as the part's instructions ask.
// ---------------------------------------------------------------------------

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

/// The item check and the predicate agree on site A, every call made inside
/// A's request scope, while B owns a permissive public type of each of A's
/// type names: A's rules follow A's types alone. On B every one of A's rows
/// is absent from a real Gather query, and B's own grouped item is listed
/// there and never on A.
#[test]
fn group_rule_check_and_predicate_agree_on_each_of_two_sites() {
    run_test(Box::pin(async {
        let app = shared_app().await;
        let sfx = Uuid::now_v7().simple().to_string();
        let sfx = &sfx[sfx.len() - 10..];
        let marker = format!("BG4kagree{sfx}");
        let doc = format!("bg4kdoc{sfx}");
        let priv_t = format!("bg4kpriv{sfx}");
        let pub_t = format!("bg4kpub{sfx}");
        let (site_a, site_b) = (Uuid::now_v7(), Uuid::now_v7());
        for id in [site_a, site_b] {
            sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
                .bind(id)
                .bind(format!("bg4k-{}", id.simple()))
                .execute(&app.db)
                .await
                .expect("create a site");
        }
        {
            // Runs after every other cleanup (the users' included): the
            // sites' items, then the sites, which take their group types and
            // relationships; then nothing the run made is left.
            let db = app.db.clone();
            let types = vec![doc.clone(), priv_t.clone(), pub_t.clone()];
            defer_cleanup(move || async move {
                let sites = vec![site_a, site_b];
                for sql in [
                    "DELETE FROM item_revision WHERE tenant_id = ANY($1)",
                    "DELETE FROM item WHERE tenant_id = ANY($1)",
                    "DELETE FROM url_alias WHERE tenant_id = ANY($1)",
                ] {
                    sqlx::query(sql).bind(&sites).execute(&db).await.ok();
                }
                // One statement per site, never `id = ANY`: deleting a site
                // locks its `system` role and that role's grants, while creating
                // a network type locks every site's `system` role, and deleting
                // one every site's grant for it, in another order. Two sites in
                // one statement deadlock with a concurrent type seed (BG106e).
                for site in &sites {
                    sqlx::query("DELETE FROM tenant WHERE id = $1")
                        .bind(site)
                        .execute(&db)
                        .await
                        .ok();
                }
                for t in &types {
                    ItemType::delete(&db, t).await.ok();
                }
                let left: i64 = sqlx::query_scalar(
                    "SELECT (SELECT COUNT(*) FROM item WHERE type = ANY($1)) \
                     + (SELECT COUNT(*) FROM item_type WHERE type = ANY($1)) \
                     + (SELECT COUNT(*) FROM group_type WHERE machine_name = ANY($1)) \
                     + (SELECT COUNT(*) FROM group_relationship WHERE tenant_id = ANY($2)) \
                     + (SELECT COUNT(*) FROM tenant WHERE id = ANY($2))",
                )
                .bind(&types)
                .bind(&sites)
                .fetch_one(&db)
                .await
                .expect("count leftovers");
                assert_eq!(left, 0, "the two site run leaves nothing behind");
            });
        }
        app.state
            .content_types()
            .create(&doc, "BG4k doc", None, serde_json::json!({ "fields": [] }))
            .await
            .expect("create doc type");
        let content = vec![GroupContentType {
            item_type: doc.clone(),
            cardinality: 2,
        }];

        // A: one private and one public type.
        let mut a_priv = GroupType::new(&priv_t, "Private", GroupVisibility::Private);
        a_priv.content_types = content.clone();
        a_priv.roles = vec![
            role(
                "visitor",
                RoleScope::Outsider,
                &[ANON, AUTH],
                false,
                &["view group", "view content"],
            ),
            role(
                "member",
                RoleScope::Insider,
                &[AUTH],
                false,
                &["view group", "view content", "update own content"],
            ),
        ];
        let mut a_pub = GroupType::new(&pub_t, "Public", GroupVisibility::Public);
        a_pub.content_types = content.clone();
        a_pub.roles = vec![
            role(
                "visitor",
                RoleScope::Outsider,
                &[ANON, AUTH],
                false,
                &["view group"],
            ),
            role(
                "member",
                RoleScope::Insider,
                &[AUTH],
                false,
                &["view group", "view content"],
            ),
        ];
        // B: the same names, public, every outsider an administrator.
        let mut b_types = Vec::new();
        for name in [&priv_t, &pub_t] {
            let mut t = GroupType::new(name, "B's own", GroupVisibility::Public);
            t.content_types = content.clone();
            t.roles = vec![role(
                "visitor",
                RoleScope::Outsider,
                &[ANON, AUTH],
                true,
                &[],
            )];
            b_types.push(t);
        }
        let groups = app.state.groups();
        for t in [&a_priv, &a_pub] {
            on(site_a, groups.save_type(t))
                .await
                .expect("save A's type");
        }
        for t in &b_types {
            on(site_b, groups.save_type(t))
                .await
                .expect("save B's type of the same name");
        }

        // Users.
        let auth = |id: Uuid| {
            UserContext::authenticated(id, vec!["access content".to_string()])
                .with_roles(vec![AUTH.to_string()])
        };
        let mut anonymous = UserContext::anonymous();
        anonymous.permissions = vec!["access content".to_string()];
        // An account belongs to one site: these are A's own.
        let real_user_on = |tenant: Uuid| async move {
            let id = real_user(app).await;
            app.put_account_on_tenant(id, tenant).await;
            id
        };
        let outsider = auth(real_user_on(site_a).await);
        let insider = auth(real_user_on(site_a).await);
        let pending = auth(real_user_on(site_a).await);
        let users: Vec<(&str, &UserContext)> = vec![
            ("anonymous", &anonymous),
            ("outsider", &outsider),
            ("insider", &insider),
            ("pending", &pending),
        ];

        // A's groups and items.
        let creator = UserContext::administrator(real_user_on(site_a).await, vec![]);
        let creator_b = UserContext::administrator(real_user_on(site_b).await, vec![]);
        let t = |n: &str| format!("{marker} {n}");
        let gp = on(
            site_a,
            groups.create_group(&priv_t, &t("private group"), 1, &creator),
        )
        .await
        .expect("A's private group")
        .id;
        let gq = on(
            site_a,
            groups.create_group(&pub_t, &t("public group"), 1, &creator),
        )
        .await
        .expect("A's public group")
        .id;
        let nobody = Uuid::nil();
        let i0 = on(site_a, make_item(app, &doc, t("ungrouped"), nobody, 1)).await;
        let i1 = on(
            site_a,
            make_item(app, &doc, t("private content"), nobody, 1),
        )
        .await;
        let i2 = on(site_a, make_item(app, &doc, t("public content"), nobody, 1)).await;
        let i3 = on(
            site_a,
            make_item(app, &doc, t("private by insider"), insider.id, 1),
        )
        .await;
        for (g, i) in [(gp, i1), (gq, i2), (gp, i3)] {
            on(site_a, groups.add_content(g, i))
                .await
                .expect("add content on A");
        }
        for g in [gp, gq] {
            on(
                site_a,
                groups.add_member(g, insider.id, MemberState::Active),
            )
            .await
            .expect("insider joins");
        }
        on(
            site_a,
            groups.add_member(gp, pending.id, MemberState::Pending),
        )
        .await
        .expect("pending member");
        let items: Vec<(&str, Uuid)> = vec![
            ("private group", gp),
            ("public group", gq),
            ("ungrouped", i0),
            ("private content", i1),
            ("public content", i2),
            ("private by insider", i3),
        ];
        let ids: Vec<Uuid> = items.iter().map(|(_, id)| *id).collect();
        // B's own group and item, for the listing on B.
        let gb = on(
            site_b,
            groups.create_group(&priv_t, &t("B group"), 1, &creator_b),
        )
        .await
        .expect("B's group")
        .id;
        let ib = on(site_b, make_item(app, &doc, t("B content"), nobody, 1)).await;
        on(site_b, groups.add_content(gb, ib))
            .await
            .expect("add content on B");

        // The matrix on A.
        let mut failures = Vec::new();
        let mut view: HashMap<(&str, Uuid), bool> = HashMap::new();
        on(site_a, async {
            let mut loaded = HashMap::new();
            for id in &ids {
                loaded.insert(*id, Item::find_by_id(&app.db, *id).await.unwrap().unwrap());
            }
            for (uname, user) in &users {
                for op in OPS {
                    let sql = predicate_ids(app, user, op, &ids).await;
                    for (iname, id) in &items {
                        let decision = groups.decide(&loaded[id], op, user).await.expect("decide");
                        if (decision != GroupDecision::Deny) != sql.contains(id) {
                            failures.push(format!(
                                "{uname} {op} {iname}: check {decision:?}, predicate {}",
                                sql.contains(id)
                            ));
                        }
                        if op == "view" {
                            let full = app
                                .state
                                .items()
                                .check_access(&loaded[id], op, user)
                                .await
                                .expect("check_access");
                            view.insert((uname, *id), full);
                        }
                    }
                }
                let seen = gather_ids(app, user, &marker).await;
                let expected: BTreeSet<Uuid> = ids
                    .iter()
                    .copied()
                    .filter(|id| view[&(*uname, *id)])
                    .collect();
                if seen != expected {
                    failures.push(format!(
                        "{uname} gather on A: got {seen:?}, check admits {expected:?}"
                    ));
                }
            }
        })
        .await;
        assert!(
            failures.is_empty(),
            "disagreements on A:\n{}",
            failures.join("\n")
        );
        // Pinned: A's private type, not B's public one of the same name.
        for (u, id, want) in [
            ("outsider", i1, false),
            ("anonymous", gp, false),
            ("pending", i1, false),
            ("insider", i1, true),
            ("insider", i3, true),
            ("outsider", i2, false),
            ("insider", i2, true),
            ("anonymous", i0, true),
        ] {
            assert_eq!(view[&(u, id)], want, "{u} view {id} on A");
        }

        // On B: none of A's rows, B's own item shown.
        on(site_b, async {
            for id in &ids {
                assert!(
                    Item::find_by_id(&app.db, *id).await.unwrap().is_none(),
                    "B loads A's item {id}"
                );
            }
            for (uname, user) in &users {
                let seen = gather_ids(app, user, &marker).await;
                assert!(
                    seen.iter().all(|id| !ids.contains(id)),
                    "{uname} lists A's rows on B: {seen:?}"
                );
                assert!(
                    seen.contains(&ib),
                    "{uname} does not see B's own public content on B"
                );
            }
        })
        .await;
        let on_a = on(site_a, gather_ids(app, &anonymous, &marker)).await;
        assert!(
            !on_a.contains(&ib) && !on_a.contains(&gb),
            "A lists B's rows"
        );
    }));
}
