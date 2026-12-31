#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every SQL item visibility predicate agrees with the one access rule
//! (B401).
//!
//! The rule is `trovato_kernel::access::decide_item_access`, the pure
//! function `ItemService::check_access` answers with. Several listings
//! re encode it in SQL, so they can pre select the visible items in the
//! database. This test generates a site (2,000 items of two content types,
//! published or not, promoted or not, by several authors, on Live, an
//! Accessible stage and an Internal stage, in no group, a public group or a
//! private group, plus the groups themselves) and 30 viewers (anonymous with
//! and without `access content`, signed in with and without it, `use stages`
//! holders reading a chosen stage, type specific and own permissions,
//! `view own unpublished content`, an administrator, `bypass group access`
//! holders, group outsiders, pending and invited members, active members
//! with and without a group role; B480 adds clubs, a group type listed as
//! content of the private type that does not govern view, two of them in a
//! private group, leagues (a listed group type that does govern view), an
//! active member of one club, and a `bypass group access` holder whose group role
//! grants unpublished items). For every viewer it computes `V`, the
//! items the rule lets them view, from the facts `check_access` gathers, and
//! runs every predicate over the same items.
//!
//! What each predicate must admit, with `S` the stages the viewer's request
//! reads (`read_stages`), `P` the published items and `L` the Live ones:
//!
//! | Predicate | Where | Must admit |
//! |---|---|---|
//! | search | `ItemService::search_visibility`, `SearchService` | exactly `V ∩ S`, and a total of that many |
//! | MCP recent items | `ItemService::recent_published_for` | exactly `V ∩ L ∩ P` (nothing checks the rows after) |
//! | sitemap | `routes::sitemap::sitemap_item_rows` | exactly the anonymous `V ∩ L ∩ P` |
//! | Pagefind | `cron::indexable_documents_for` | exactly the anonymous `V ∩ L ∩ P` |
//! | Gather | `GatherQueryBuilder` with the group predicate | a superset of `V ∩ S`; `check_access` follows |
//! | REST and MCP item lists | `ItemService::list_filtered` | a superset of `V ∩ P` (of `V` for an administrator); `check_access` follows |
//! | REST items of a type | `Item::list_of_type` | a superset of `V`; `check_access` follows |
//! | autocomplete | `ItemService::title_prefix_candidates` | a superset of `V ∩ P`; `check_access` follows |
//! | front page | `Item::list_promoted` | a superset of `V ∩ L ∩ P` among promoted items; `check_access` follows |
//! | plugin `query-items` | `Item::list_filtered_on_stages` | a superset of `V ∩ S`; `check_access` follows |
//! | series and book listings | plugin `query-raw` over-approximation (`type`, `status`, a JSON field, a plugin table), then the `visible-items` host call | exactly `V` for `view`, decided by `ItemService::access_batch`; `plugin_item_listing_access_test` pins it (B435) |
//!
//! The site's plugins answer Neutral for the generated content types, so a
//! plugin's Grant (which search leaves out by design) never comes up here.
//!
//! Every disagreement is printed with the item and viewer that show it.
//! The generator is seeded, so a failure reproduces.
//!
//! Written before any predicate is fixed, and not edited by the steps that
//! fix them. Extended once, by B480, whose brief asked for cases covering its
//! two changes: the clubs, the leagues and the two viewers above, nothing
//! else.
//!
//! Requires Postgres + Redis (the shared `TestApp`).

mod common;

use common::{defer_cleanup, run_test, shared_app};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use trovato_kernel::access::decide_item_access;
use trovato_kernel::gather::{
    FilterOperator, FilterValue, GatherQueryBuilder, QueryDefinition, QueryFilter,
};
use trovato_kernel::group::{
    GroupContentType, GroupRole, GroupType, GroupVisibility, MemberState, RoleScope,
};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{Item, ItemType};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const SEED: u64 = 401;
const ITEMS: usize = 2000;
const AUTH: &str = "authenticated";
const ANON: &str = "anonymous";
const EVERYTHING: i64 = 1_000_000;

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

/// A real `users` row: `item.author_id` and group memberships reference
/// `users`. Removed by the test's cleanup.
async fn real_user(app: &common::TestApp, made: &Arc<Mutex<Vec<Uuid>>>) -> Uuid {
    let id = Uuid::now_v7();
    let name = format!("b401u{}", id.simple());
    sqlx::query("INSERT INTO users (id, name, pass, mail) VALUES ($1, $2, '', $3)")
        .bind(id)
        .bind(&name)
        .bind(format!("{name}@example.invalid"))
        .execute(&app.db)
        .await
        .expect("insert user");
    made.lock().unwrap().push(id);
    id
}

/// A stage of `visibility`, removed by the test's cleanup.
async fn make_stage(app: &common::TestApp, name: &str, visibility: &str) -> Uuid {
    let id = Uuid::now_v7();
    let now = chrono::Utc::now().timestamp();
    sqlx::query(
        "INSERT INTO category_tag (id, category_id, label, weight, created, changed) \
         VALUES ($1, 'stages', $2, 0, $3, $3)",
    )
    .bind(id)
    .bind(name)
    .bind(now)
    .execute(&app.db)
    .await
    .expect("insert stage tag");
    sqlx::query(
        "INSERT INTO stage_config (tag_id, machine_name, visibility, is_default) \
         VALUES ($1, $2, $3, false)",
    )
    .bind(id)
    .bind(name)
    .bind(visibility)
    .execute(&app.db)
    .await
    .expect("insert stage config");
    id
}

/// One generated viewer.
struct Viewer {
    name: String,
    ctx: UserContext,
    /// The stage their request asks to read (`read_stages` decides what
    /// they get).
    requested: Option<Uuid>,
}

/// How an item came about, for printing a counterexample.
#[derive(Clone)]
struct Made {
    item_type: String,
    published: bool,
    promoted: bool,
    stage: &'static str,
    group: &'static str,
    author: Uuid,
}

fn describe(made: &Made, viewer: &Viewer, users: &HashMap<Uuid, String>) -> String {
    let author = if made.author == viewer.ctx.id && viewer.ctx.authenticated {
        "the viewer".to_string()
    } else if made.author.is_nil() {
        "the nil user".to_string()
    } else {
        users
            .get(&made.author)
            .cloned()
            .unwrap_or_else(|| "someone else".to_string())
    };
    format!(
        "{} item, {}, {}, on {}, in {}, by {author}",
        made.item_type,
        if made.published {
            "published"
        } else {
            "unpublished"
        },
        if made.promoted {
            "promoted"
        } else {
            "not promoted"
        },
        made.stage,
        made.group,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Contract {
    /// The predicate's rows are exactly the expected items.
    Exact,
    /// The predicate's rows include every expected item; a `check_access`
    /// pass drops the rest.
    Superset,
}

/// The comparisons so far.
struct Tally<'a> {
    mine: &'a BTreeSet<Uuid>,
    made: &'a HashMap<Uuid, Made>,
    users: &'a HashMap<Uuid, String>,
    failures: Vec<String>,
    supersets: Vec<String>,
    checked: usize,
}

impl Tally<'_> {
    /// Compare one predicate's rows for one viewer with the items the rule
    /// admits, under `contract`.
    fn compare(
        &mut self,
        surface: &str,
        contract: Contract,
        viewer: &Viewer,
        rows: &BTreeSet<Uuid>,
        expected: &BTreeSet<Uuid>,
    ) {
        self.checked += 1;
        let rows: BTreeSet<Uuid> = rows.intersection(self.mine).copied().collect();
        let missing: Vec<Uuid> = expected.difference(&rows).copied().collect();
        let extra: Vec<Uuid> = rows.difference(expected).copied().collect();
        if !missing.is_empty() {
            self.report(
                surface,
                viewer,
                "items the rule allows are missing",
                &missing,
            );
        }
        if contract == Contract::Exact && !extra.is_empty() {
            self.report(
                surface,
                viewer,
                "items the rule denies are admitted",
                &extra,
            );
        }
        if contract == Contract::Superset && !extra.is_empty() {
            self.supersets.push(format!(
                "{surface}, {}: {} rows for check_access to drop",
                viewer.name,
                extra.len()
            ));
        }
    }

    fn report(&mut self, surface: &str, viewer: &Viewer, what: &str, which: &[Uuid]) {
        let examples: Vec<String> = which
            .iter()
            .take(3)
            .map(|id| {
                format!(
                    "      {id}: {}",
                    describe(&self.made[id], viewer, self.users)
                )
            })
            .collect();
        self.failures.push(format!(
            "{surface}, {}: {} {what}\n{}",
            viewer.name,
            which.len(),
            examples.join("\n")
        ));
    }
}

/// This test reads every item in the network, so it takes the network to itself.
static EVERY_ITEM: common::SiteLock = common::SiteLock::new("access_agreement_every_item");

#[test]
fn every_sql_visibility_predicate_agrees_with_the_access_rule() {
    run_test(async {
        // It lists every item a viewer may see and compares the list with the rule, so
        // a row the other copy adds or removes meanwhile is a mismatch it did not
        // cause; and two copies at once on the whole database take minutes.
        EVERY_ITEM.hold().await;
        let app = shared_app().await;
        let sfx = Uuid::now_v7().simple().to_string();
        let sfx = &sfx[sfx.len() - 10..];
        // An alphabetic marker, one search word in every title.
        let marker: String = format!(
            "agreeb{}",
            sfx.chars()
                .map(|c| {
                    let d = c.to_digit(16).unwrap() as u8;
                    (b'a' + d) as char
                })
                .collect::<String>()
        );
        let t1 = format!("b401a{sfx}");
        let t2 = format!("b401b{sfx}");
        let pub_t = format!("b401p{sfx}");
        let priv_t = format!("b401q{sfx}");
        let club_t = format!("b401c{sfx}");
        let league_t = format!("b401d{sfx}");
        let made: Arc<Mutex<Vec<Uuid>>> = Arc::new(Mutex::new(Vec::new()));
        let stages_made: Arc<Mutex<Vec<Uuid>>> = Arc::new(Mutex::new(Vec::new()));

        // Cleanup first, so a failing assert still leaves nothing behind;
        // then a check that nothing the test made is left.
        {
            let db = app.db.clone();
            let types = vec![
                t1.clone(),
                t2.clone(),
                pub_t.clone(),
                priv_t.clone(),
                club_t.clone(),
                league_t.clone(),
            ];
            let (marker, made, stages_made) = (marker.clone(), made.clone(), stages_made.clone());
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
                for t in &types[2..] {
                    if let Err(e) = groups.delete_type(t).await {
                        failed.push(format!("delete group type {t}: {e:#}"));
                    }
                }
                let users: Vec<Uuid> = made.lock().unwrap().clone();
                for (what, sql) in [
                    (
                        "relationships",
                        "DELETE FROM group_relationship WHERE group_id = ANY($1) \
                         OR (target_type = 'item' AND target_id = ANY($1)) \
                         OR (target_type = 'user' AND target_id = ANY($2))",
                    ),
                    (
                        "group stats",
                        "DELETE FROM group_stats WHERE group_id = ANY($1)",
                    ),
                    (
                        "items",
                        "DELETE FROM item WHERE id = ANY($1) OR author_id = ANY($2)",
                    ),
                ] {
                    if let Err(e) = sqlx::query(sql).bind(&ids).bind(&users).execute(&db).await {
                        failed.push(format!("delete {what}: {e}"));
                    }
                }
                for t in &types {
                    if let Err(e) = common::remove_type(&db, t).await {
                        failed.push(format!("delete item type {t}: {e:#}"));
                    }
                }
                let stages: Vec<Uuid> = stages_made.lock().unwrap().clone();
                for (what, sql) in [
                    (
                        "stage config",
                        "DELETE FROM stage_config WHERE tag_id = ANY($1)",
                    ),
                    ("stage tags", "DELETE FROM category_tag WHERE id = ANY($1)"),
                ] {
                    if let Err(e) = sqlx::query(sql).bind(&stages).execute(&db).await {
                        failed.push(format!("delete {what}: {e}"));
                    }
                }
                if let Err(e) = sqlx::query("DELETE FROM users WHERE id = ANY($1)")
                    .bind(&users)
                    .execute(&db)
                    .await
                {
                    failed.push(format!("delete users: {e}"));
                }

                let mut every: Vec<Uuid> = users.clone();
                every.extend(&ids);
                every.extend(&stages);
                let left: Result<Vec<(String, i64)>, sqlx::Error> = sqlx::query_as(
                    "SELECT 'item', COUNT(*) FROM item \
                       WHERE title LIKE $1 OR id = ANY($2) OR type = ANY($3) \
                     UNION ALL SELECT 'item_type', COUNT(*) FROM item_type WHERE type = ANY($3) \
                     UNION ALL SELECT 'group_type', COUNT(*) FROM group_type \
                       WHERE machine_name = ANY($3) \
                     UNION ALL SELECT 'group_relationship', COUNT(*) FROM group_relationship \
                       WHERE group_id = ANY($2) OR target_id = ANY($2) \
                     UNION ALL SELECT 'stage_config', COUNT(*) FROM stage_config \
                       WHERE tag_id = ANY($2) \
                     UNION ALL SELECT 'category_tag', COUNT(*) FROM category_tag_rows \
                       WHERE id = ANY($2) \
                     UNION ALL SELECT 'users', COUNT(*) FROM users WHERE id = ANY($2)",
                )
                .bind(&like)
                .bind(&every)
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
                    "the agreement test's cleanup failed:\n{}",
                    failed.join("\n")
                );
            });
        }

        // ---------------------------------------------------------------
        // The site
        // ---------------------------------------------------------------

        for t in [&t1, &t2] {
            app.state
                .content_types()
                .create(
                    t,
                    "B401 agreement",
                    None,
                    serde_json::json!({ "fields": [] }),
                )
                .await
                .expect("create content type");
        }
        let accessible = make_stage(app, &format!("b401acc{sfx}"), "accessible").await;
        let internal = make_stage(app, &format!("b401int{sfx}"), "internal").await;
        stages_made.lock().unwrap().extend([accessible, internal]);

        let content = vec![
            GroupContentType {
                item_type: t1.clone(),
                cardinality: 1,
            },
            GroupContentType {
                item_type: t2.clone(),
                cardinality: 1,
            },
        ];
        let roles = vec![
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
                &["view group", "view content", "view own unpublished content"],
            ),
            role(
                "editor",
                RoleScope::Individual,
                &[],
                &["view unpublished content", "view unpublished group"],
            ),
        ];
        let mut public_type = GroupType::new(&pub_t, "B401 public", GroupVisibility::Public);
        public_type.content_types = content.clone();
        public_type.roles = roles.clone();
        let mut private_type = GroupType::new(&priv_t, "B401 private", GroupVisibility::Private);
        private_type.content_types = content.clone();
        private_type.roles = roles.clone();
        // A public club type that does not govern view itself (B480): a club
        // in a private group is hidden by that group alone.
        let mut club_type = GroupType::new(&club_t, "B480 club", GroupVisibility::Public);
        club_type.governs = vec!["update".to_string(), "delete".to_string()];
        club_type.roles = roles.clone();
        // A league type that does govern view (B480): a league in Q1 is
        // decided by its own type and by Q1, so their answers can differ.
        let mut league_type = GroupType::new(&league_t, "B480 league", GroupVisibility::Public);
        league_type.roles = roles.clone();
        for t in [&club_type, &league_type, &public_type, &private_type] {
            app.state
                .groups()
                .save_type(t)
                .await
                .expect("save group type");
        }
        // The private type lists the club as content (B480). `save_type`
        // refuses a group type listed as content (`GroupTypeError::Nested`),
        // so this is written into the stored config directly, as only a
        // write past the kernel's validation could; the rule hides such a
        // club all the same.
        sqlx::query(
            "UPDATE group_type SET config = jsonb_set(config, '{content_types}', \
             (config->'content_types') || $2::jsonb) WHERE machine_name = $1",
        )
        .bind(&priv_t)
        .bind(serde_json::json!([
            { "item_type": club_t, "cardinality": 1 },
            { "item_type": league_t, "cardinality": 1 },
        ]))
        .execute(&app.db)
        .await
        .expect("list the club type as content of the private type");
        app.state
            .items()
            .group_rules()
            .reload()
            .await
            .expect("reload the group types");

        // Viewers.
        let base =
            |extra: &[&str]| -> Vec<String> { extra.iter().map(|s| s.to_string()).collect() };
        let mut viewers: Vec<Viewer> = Vec::new();
        let anon = |perms: &[&str]| {
            let mut u = UserContext::anonymous();
            u.permissions = base(perms);
            u
        };
        for (name, perms) in [
            ("anonymous without access content", vec![]),
            ("anonymous with access content", vec!["access content"]),
            (
                "anonymous with view own unpublished content",
                vec!["access content", "view own unpublished content"],
            ),
            (
                "anonymous with view any content",
                vec!["access content", "view any content"],
            ),
        ] {
            viewers.push(Viewer {
                name: name.to_string(),
                ctx: anon(&perms),
                requested: None,
            });
        }
        let any_t1 = format!("view any {t1}");
        let own_t2 = format!("view own {t2}");
        let t1_content = format!("view {t1} content");
        let signed_in: Vec<(&str, Vec<&str>, Option<Uuid>)> = vec![
            ("signed in without access content", vec![], None),
            (
                "signed in with access content",
                vec!["access content"],
                None,
            ),
            (
                "author with view own unpublished content",
                vec!["access content", "view own unpublished content"],
                None,
            ),
            (
                "author with view own content",
                vec!["access content", "view own content"],
                None,
            ),
            (
                "holder of view any content",
                vec!["access content", "view any content"],
                None,
            ),
            (
                "holder of view any <t1>",
                vec!["access content", &any_t1],
                None,
            ),
            (
                "author with view own <t2>",
                vec!["access content", &own_t2],
                None,
            ),
            (
                "holder of view <t1> content",
                vec!["access content", &t1_content],
                None,
            ),
            (
                "stage user reading the Internal stage",
                vec!["access content", "use stages"],
                Some(internal),
            ),
            (
                "stage user with view any content reading the Internal stage",
                vec!["access content", "use stages", "view any content"],
                Some(internal),
            ),
            (
                "stage user reading the Accessible stage",
                vec!["access content", "use stages"],
                Some(accessible),
            ),
            (
                "stage author with view own content reading the Internal stage",
                vec!["access content", "use stages", "view own content"],
                Some(internal),
            ),
            (
                "stage author with view own unpublished content reading the Internal stage",
                vec![
                    "access content",
                    "use stages",
                    "view own unpublished content",
                ],
                Some(internal),
            ),
            (
                "stage user with view any <t1> reading the Internal stage",
                vec!["access content", "use stages", &any_t1],
                Some(internal),
            ),
            (
                "viewer without use stages asking for the Internal stage",
                vec!["access content"],
                Some(internal),
            ),
            (
                "holder of bypass group access",
                vec!["access content", "bypass group access"],
                None,
            ),
            (
                "stage user with bypass group access reading the Internal stage",
                vec!["access content", "bypass group access", "use stages"],
                Some(internal),
            ),
            ("group outsider", vec!["access content"], None),
            (
                "pending member of the public groups",
                vec!["access content"],
                None,
            ),
            (
                "pending member of the private groups",
                vec!["access content"],
                None,
            ),
            (
                "invited member of the private groups",
                vec!["access content"],
                None,
            ),
            (
                "active member of the public groups",
                vec!["access content"],
                None,
            ),
            (
                "active member of the private groups",
                vec!["access content"],
                None,
            ),
            (
                "active private member with the editor role",
                vec!["access content"],
                None,
            ),
            (
                "active member of every group with the editor role, reading the Internal stage",
                vec!["access content", "use stages"],
                Some(internal),
            ),
            ("active private member without access content", vec![], None),
            (
                "active member of club C1 in the private group Q1",
                vec!["access content"],
                None,
            ),
            (
                "holder of bypass group access with the editor role in the private groups",
                vec!["access content", "bypass group access"],
                None,
            ),
        ];
        for (name, perms, requested) in signed_in {
            let id = real_user(app, &made).await;
            viewers.push(Viewer {
                name: name.to_string(),
                ctx: UserContext::authenticated(id, base(&perms))
                    .with_roles(vec![AUTH.to_string()]),
                requested,
            });
        }
        let admin_id = real_user(app, &made).await;
        viewers.push(Viewer {
            name: "administrator".to_string(),
            ctx: UserContext::administrator(admin_id, vec![]),
            requested: Some(internal),
        });
        assert!(viewers.len() >= 30, "at least 30 viewers");
        let by_name = |name: &str| -> Uuid {
            viewers
                .iter()
                .find(|v| v.name == name)
                .unwrap_or_else(|| panic!("viewer {name}"))
                .ctx
                .id
        };
        let mut user_names: HashMap<Uuid, String> =
            viewers.iter().map(|v| (v.ctx.id, v.name.clone())).collect();
        user_names.remove(&Uuid::nil());

        // Groups, made by someone outside the viewers.
        let creator = UserContext::administrator(real_user(app, &made).await, vec![]);
        let groups = app.state.groups();
        let mut group_ids: BTreeMap<&'static str, Uuid> = BTreeMap::new();
        for (key, t, status) in [
            ("public group P1", &pub_t, 1),
            ("public group P2 (unpublished)", &pub_t, 0),
            ("private group Q1", &priv_t, 1),
            ("private group Q2 (unpublished)", &priv_t, 0),
            ("club C1 in the private group Q1", &club_t, 1),
            ("club C2 in the private group Q1 (unpublished)", &club_t, 0),
            ("club C3 in no group", &club_t, 1),
            ("league L1 in the private group Q1", &league_t, 1),
            (
                "league L2 in the private group Q1 (unpublished)",
                &league_t,
                0,
            ),
        ] {
            let g = groups
                .create_group(t, &format!("{marker} {key}"), status, &creator)
                .await
                .expect("create group")
                .id;
            group_ids.insert(key, g);
        }
        let (p1, p2, q1, q2) = (
            group_ids["public group P1"],
            group_ids["public group P2 (unpublished)"],
            group_ids["private group Q1"],
            group_ids["private group Q2 (unpublished)"],
        );
        let member = |g: Uuid, who: &str, state: MemberState| (g, by_name(who), state);
        for (g, uid, state) in [
            member(
                p1,
                "pending member of the public groups",
                MemberState::Pending,
            ),
            member(
                p2,
                "pending member of the public groups",
                MemberState::Pending,
            ),
            member(
                q1,
                "pending member of the private groups",
                MemberState::Pending,
            ),
            member(
                q2,
                "pending member of the private groups",
                MemberState::Pending,
            ),
            member(
                q1,
                "invited member of the private groups",
                MemberState::Invited,
            ),
            member(
                q2,
                "invited member of the private groups",
                MemberState::Invited,
            ),
            member(
                p1,
                "active member of the public groups",
                MemberState::Active,
            ),
            member(
                p2,
                "active member of the public groups",
                MemberState::Active,
            ),
            member(
                q1,
                "active member of the private groups",
                MemberState::Active,
            ),
            member(
                q2,
                "active member of the private groups",
                MemberState::Active,
            ),
            member(
                q1,
                "active private member with the editor role",
                MemberState::Active,
            ),
            member(
                q2,
                "active private member with the editor role",
                MemberState::Active,
            ),
            member(
                q1,
                "active private member without access content",
                MemberState::Active,
            ),
            member(
                group_ids["club C1 in the private group Q1"],
                "active member of club C1 in the private group Q1",
                MemberState::Active,
            ),
            member(
                q1,
                "holder of bypass group access with the editor role in the private groups",
                MemberState::Active,
            ),
            member(
                q2,
                "holder of bypass group access with the editor role in the private groups",
                MemberState::Active,
            ),
        ] {
            groups.add_member(g, uid, state).await.expect("add member");
        }
        for g in [q1, q2] {
            for who in [
                "active private member with the editor role",
                "holder of bypass group access with the editor role in the private groups",
            ] {
                groups
                    .set_individual_roles(g, by_name(who), &["editor".to_string()])
                    .await
                    .expect("editor role");
            }
        }
        // The clubs listed in Q1 (B480), written directly: `add_content`
        // refuses a group item as content (`GroupError::Nested`).
        for club in [
            "club C1 in the private group Q1",
            "club C2 in the private group Q1 (unpublished)",
            "league L1 in the private group Q1",
            "league L2 in the private group Q1 (unpublished)",
        ] {
            sqlx::query(
                "INSERT INTO group_relationship \
                 (id, group_id, kind, target_type, target_id, state, created) \
                 VALUES ($1, $2, 'content', 'item', $3, 'active', $4)",
            )
            .bind(Uuid::now_v7())
            .bind(q1)
            .bind(group_ids[club])
            .bind(chrono::Utc::now().timestamp())
            .execute(&app.db)
            .await
            .expect("list the club in Q1");
        }
        let everywhere = by_name(
            "active member of every group with the editor role, reading the Internal stage",
        );
        for g in [p1, p2, q1, q2] {
            groups
                .add_member(g, everywhere, MemberState::Active)
                .await
                .expect("add member");
            groups
                .set_individual_roles(g, everywhere, &["editor".to_string()])
                .await
                .expect("editor role");
        }

        // Items.
        let mut rng = StdRng::seed_from_u64(SEED);
        let authors: Vec<Uuid> = std::iter::once(Uuid::nil())
            .chain(
                viewers
                    .iter()
                    .filter(|v| v.ctx.authenticated)
                    .map(|v| v.ctx.id),
            )
            .collect();
        let group_choices: [(&'static str, Option<Uuid>); 5] = [
            ("no group", None),
            ("public group P1", Some(p1)),
            ("public group P2 (unpublished)", Some(p2)),
            ("private group Q1", Some(q1)),
            ("private group Q2 (unpublished)", Some(q2)),
        ];
        let mut ids = Vec::with_capacity(ITEMS);
        let mut types = Vec::with_capacity(ITEMS);
        let mut titles = Vec::with_capacity(ITEMS);
        let mut author_ids = Vec::with_capacity(ITEMS);
        let mut statuses: Vec<i16> = Vec::with_capacity(ITEMS);
        let mut promotes: Vec<i16> = Vec::with_capacity(ITEMS);
        let mut stage_ids = Vec::with_capacity(ITEMS);
        let mut placements: Vec<(Uuid, Uuid)> = Vec::new();
        let mut made_items: HashMap<Uuid, Made> = HashMap::new();
        for n in 0..ITEMS {
            let id = Uuid::now_v7();
            let item_type = if rng.gen_bool(0.5) { &t1 } else { &t2 };
            let published = rng.gen_bool(0.6);
            let promoted = rng.gen_bool(0.3);
            let (stage_name, stage) = match rng.gen_range(0..10) {
                0..=4 => ("Live", LIVE_STAGE_ID),
                5..=6 => ("the Accessible stage", accessible),
                _ => ("the Internal stage", internal),
            };
            let author = authors[rng.gen_range(0..authors.len())];
            let (group_name, group) = group_choices[match rng.gen_range(0..10) {
                0..=3 => 0,
                4 => 1,
                5 => 2,
                6..=7 => 3,
                _ => 4,
            }];
            ids.push(id);
            types.push(item_type.clone());
            titles.push(format!("{marker} item {n}"));
            author_ids.push(author);
            statuses.push(i16::from(published));
            promotes.push(i16::from(promoted));
            stage_ids.push(stage);
            if let Some(g) = group {
                placements.push((g, id));
            }
            made_items.insert(
                id,
                Made {
                    item_type: if item_type == &t1 { "<t1>" } else { "<t2>" }.to_string(),
                    published,
                    promoted,
                    stage: stage_name,
                    group: group_name,
                    author,
                },
            );
        }
        let now = chrono::Utc::now().timestamp();
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, promote, sticky, stage_id, \
                               fields, created, changed, language) \
             SELECT u.id, u.type, u.title, u.author_id, u.status, u.promote, 0, u.stage_id, \
                    '{}'::jsonb, $8, $8, 'en' \
             FROM UNNEST($1::uuid[], $2::text[], $3::text[], $4::uuid[], $5::int2[], \
                         $6::int2[], $7::uuid[]) \
                  AS u(id, type, title, author_id, status, promote, stage_id)",
        )
        .bind(&ids)
        .bind(&types)
        .bind(&titles)
        .bind(&author_ids)
        .bind(&statuses)
        .bind(&promotes)
        .bind(&stage_ids)
        .bind(now)
        .execute(&app.db)
        .await
        .expect("insert the generated items");
        for (g, id) in &placements {
            groups.add_content(*g, *id).await.expect("add content");
        }
        for (key, g) in &group_ids {
            made_items.insert(
                *g,
                Made {
                    item_type: if key.starts_with("public") {
                        "public group"
                    } else if key.starts_with("club") {
                        "club"
                    } else if key.starts_with("league") {
                        "league"
                    } else {
                        "private group"
                    }
                    .to_string(),
                    published: !key.contains("unpublished"),
                    promoted: false,
                    stage: "Live",
                    group: key,
                    author: creator.id,
                },
            );
        }
        let all_ids: Vec<Uuid> = made_items.keys().copied().collect();
        let mine: BTreeSet<Uuid> = all_ids.iter().copied().collect();
        let mut items: Vec<Item> = Item::find_by_ids(&app.db, &all_ids)
            .await
            .expect("load the items");
        items.sort_by_key(|i| i.id);
        assert_eq!(items.len(), ITEMS + group_ids.len());
        let live_published: BTreeSet<Uuid> = items
            .iter()
            .filter(|i| i.stage_id == LIVE_STAGE_ID && i.status == 1)
            .map(|i| i.id)
            .collect();
        let published: BTreeSet<Uuid> = items
            .iter()
            .filter(|i| i.status == 1)
            .map(|i| i.id)
            .collect();
        let promoted: BTreeSet<Uuid> = items
            .iter()
            .filter(|i| i.promote == 1)
            .map(|i| i.id)
            .collect();
        let stage_of: HashMap<Uuid, Uuid> = items.iter().map(|i| (i.id, i.stage_id)).collect();
        let type_names = [
            t1.clone(),
            t2.clone(),
            pub_t.clone(),
            priv_t.clone(),
            club_t.clone(),
            league_t.clone(),
        ];

        // ---------------------------------------------------------------
        // The rule and the predicates
        // ---------------------------------------------------------------

        let service = app.state.items();
        let mut tally = Tally {
            mine: &mine,
            made: &made_items,
            users: &user_names,
            failures: Vec::new(),
            supersets: Vec::new(),
            checked: 0,
        };

        for viewer in &viewers {
            let ctx = &viewer.ctx;
            let facts = service
                .access_facts_batch(&items, "view", ctx)
                .await
                .expect("gather facts");
            let allowed: BTreeSet<Uuid> = items
                .iter()
                .zip(&facts)
                .filter(|(_, f)| decide_item_access(f).allowed)
                .map(|(i, _)| i.id)
                .collect();
            // B480's two changes, pinned to the answers the design gives,
            // so the rule cannot pass by agreeing with itself: a club in a
            // private group is hidden from that group's outsiders though its
            // own type does not govern view, its own active member is exempt
            // from that group's Deny, and `bypass group access` keeps what a
            // group role grants.
            let pins: Vec<(&str, bool)> = match viewer.name.as_str() {
                // L1's own type allows its outsiders `view group`; Q1's Deny
                // still hides it.
                "group outsider" => vec![
                    ("club C1 in the private group Q1", false),
                    ("club C2 in the private group Q1 (unpublished)", false),
                    ("club C3 in no group", true),
                    ("league L1 in the private group Q1", false),
                ],
                // Q1's editor role allows the unpublished L2 as content;
                // L2's own type, where they are an outsider, denies it.
                "active private member with the editor role" => {
                    vec![("league L2 in the private group Q1 (unpublished)", false)]
                }
                "active member of club C1 in the private group Q1" => {
                    vec![("club C1 in the private group Q1", true)]
                }
                "holder of bypass group access with the editor role in the private groups" => vec![
                    ("club C1 in the private group Q1", true),
                    ("club C2 in the private group Q1 (unpublished)", true),
                    ("private group Q2 (unpublished)", true),
                ],
                _ => Vec::new(),
            };
            for (key, visible) in pins {
                if allowed.contains(&group_ids[key]) != visible {
                    tally.failures.push(format!(
                        "pinned, {}: {key} should be {}",
                        viewer.name,
                        if visible { "visible" } else { "hidden" }
                    ));
                }
            }

            // The batch facts decide as `check_access` does, item by item.
            for item in items.iter().step_by(97) {
                let full = service
                    .check_access(item, "view", ctx)
                    .await
                    .expect("check_access");
                assert_eq!(
                    full,
                    allowed.contains(&item.id),
                    "{}: check_access and the rule over batch facts disagree on {}",
                    viewer.name,
                    describe(&made_items[&item.id], viewer, &user_names)
                );
            }
            let stages =
                trovato_kernel::routes::helpers::read_stages(&app.state, ctx, viewer.requested)
                    .await;
            let on_stages: BTreeSet<Uuid> = allowed
                .iter()
                .filter(|id| stages.contains(&stage_of[*id]))
                .copied()
                .collect();
            let allowed_published: BTreeSet<Uuid> =
                allowed.intersection(&published).copied().collect();
            let allowed_live_published: BTreeSet<Uuid> =
                allowed.intersection(&live_published).copied().collect();

            // Search: exact, and its total says as many.
            let visibility = service.search_visibility(ctx, &stages).await;
            let found = app
                .state
                .search()
                .search_unrecorded(&marker, &visibility, EVERYTHING, 0)
                .await
                .expect("search");
            let rows: BTreeSet<Uuid> = found.results.iter().map(|r| r.id).collect();
            tally.compare("search", Contract::Exact, viewer, &rows, &on_stages);
            if usize::try_from(found.total).unwrap() != on_stages.len() {
                tally.failures.push(format!(
                    "search total, {}: {} counted, {} visible",
                    viewer.name,
                    found.total,
                    on_stages.len()
                ));
            }

            // MCP recent items: exact, since nothing checks its rows after.
            if ctx.is_admin() || ctx.has_permission("access content") {
                let rows: BTreeSet<Uuid> = service
                    .recent_published_for(ctx, EVERYTHING)
                    .await
                    .expect("recent items")
                    .into_iter()
                    .map(|i| i.id)
                    .collect();
                tally.compare(
                    "MCP recent items",
                    Contract::Exact,
                    viewer,
                    &rows,
                    &allowed_live_published,
                );
            }

            // Gather: the candidate query, before its check_access pass.
            let definition = QueryDefinition {
                base_table: "item".to_string(),
                item_type: None,
                filters: vec![QueryFilter {
                    table_alias: None,
                    field: "title".to_string(),
                    operator: FilterOperator::Contains,
                    value: FilterValue::String(marker.clone()),
                    exposed: false,
                    exposed_label: None,
                    widget: Default::default(),
                }],
                stage_aware: true,
                ..Default::default()
            };
            let group = service
                .group_rules()
                .predicate_expr("view", ctx, None)
                .await
                .expect("group predicate");
            let sql = GatherQueryBuilder::new_with_stages(definition, stages.clone())
                .with_group_predicate(group)
                .with_viewer(Some(ctx.clone()))
                .build(1, 100_000);
            let rows: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                "SELECT (row_to_json(q)->>'id')::uuid FROM ({sql}) q"
            )))
            .fetch_all(&app.db)
            .await
            .expect("gather candidates");
            tally.compare(
                "Gather candidates",
                Contract::Superset,
                viewer,
                &rows.into_iter().collect(),
                &on_stages,
            );

            // The REST and MCP item lists, the REST items of a type, the
            // autocomplete candidates and plugin query-items, type by type.
            let mut listed = BTreeSet::new();
            let mut of_type = BTreeSet::new();
            let mut completed = BTreeSet::new();
            let mut queried = BTreeSet::new();
            for t in &type_names {
                let one = [t.clone()];
                let group = service.listing_group_predicate(ctx, Some(&one)).await;
                let status = if ctx.is_admin() { None } else { Some(1) };
                let (rows, _) = service
                    .list_filtered(Some(t), status, None, group.as_ref(), EVERYTHING, 0)
                    .await
                    .expect("list items");
                listed.extend(rows.into_iter().map(|i| i.id));
                of_type.extend(
                    Item::list_of_type(&app.db, t, group.as_ref())
                        .await
                        .expect("items of type")
                        .into_iter()
                        .map(|i| i.id),
                );
                completed.extend(
                    service
                        .title_prefix_candidates(t, &marker, group.as_ref(), EVERYTHING)
                        .await
                        .expect("autocomplete")
                        .into_iter()
                        .map(|i| i.id),
                );
                queried.extend(
                    Item::list_filtered_on_stages(&app.db, Some(t), None, &stages, EVERYTHING, 0)
                        .await
                        .expect("query-items")
                        .into_iter()
                        .map(|i| i.id),
                );
            }
            let list_expected = if ctx.is_admin() {
                allowed.clone()
            } else {
                allowed_published.clone()
            };
            tally.compare(
                "REST and MCP item lists",
                Contract::Superset,
                viewer,
                &listed,
                &list_expected,
            );
            tally.compare(
                "REST items of a type",
                Contract::Superset,
                viewer,
                &of_type,
                &allowed,
            );
            tally.compare(
                "autocomplete candidates",
                Contract::Superset,
                viewer,
                &completed,
                &allowed_published,
            );
            tally.compare(
                "plugin query-items",
                Contract::Superset,
                viewer,
                &queried,
                &on_stages,
            );

            // The front page's promoted candidates.
            let rows: BTreeSet<Uuid> = Item::list_promoted(&app.db, EVERYTHING, 0)
                .await
                .expect("promoted")
                .into_iter()
                .map(|i| i.id)
                .collect();
            let expected: BTreeSet<Uuid> = allowed_live_published
                .intersection(&promoted)
                .copied()
                .collect();
            tally.compare(
                "front page candidates",
                Contract::Superset,
                viewer,
                &rows,
                &expected,
            );

            // The sitemap and Pagefind are built as the anonymous visitor.
            if !ctx.authenticated && !ctx.is_admin() {
                let rows: BTreeSet<Uuid> =
                    trovato_kernel::routes::sitemap::sitemap_item_rows(&app.state, ctx)
                        .await
                        .expect("sitemap rows")
                        .into_iter()
                        .map(|(id, _)| id)
                        .collect();
                tally.compare(
                    "sitemap",
                    Contract::Exact,
                    viewer,
                    &rows,
                    &allowed_live_published,
                );
            }
        }

        // Pagefind, as the site's real anonymous visitor.
        let anonymous_permissions = trovato_kernel::models::Role::get_permissions(
            &app.db,
            trovato_kernel::models::role::well_known::ANONYMOUS_ROLE_ID,
        )
        .await
        .expect("anonymous permissions");
        let mut site_anonymous = UserContext::anonymous();
        site_anonymous.permissions = anonymous_permissions;
        let site_viewer = Viewer {
            name: "the site's anonymous visitor".to_string(),
            ctx: site_anonymous,
            requested: None,
        };
        let facts = service
            .access_facts_batch(&items, "view", &site_viewer.ctx)
            .await
            .expect("gather facts");
        let expected: BTreeSet<Uuid> = items
            .iter()
            .zip(&facts)
            .filter(|(i, f)| decide_item_access(f).allowed && live_published.contains(&i.id))
            .map(|(i, _)| i.id)
            .collect();
        let docs = trovato_kernel::cron::indexable_documents_for(&app.db, service, Some(&all_ids))
            .await
            .expect("pagefind documents");
        let rows: BTreeSet<Uuid> = docs.iter().map(|d| d.id).collect();
        tally.compare("Pagefind", Contract::Exact, &site_viewer, &rows, &expected);

        assert!(
            tally.checked >= 30 * 8,
            "every predicate ran for every viewer"
        );
        eprintln!(
            "access agreement: {} items, {} viewers, {} comparisons; \
             rows a check_access pass drops (documented supersets):\n{}",
            items.len(),
            viewers.len(),
            tally.checked,
            tally.supersets.join("\n")
        );
        assert!(
            tally.failures.is_empty(),
            "{} disagreements with the access rule (seed {SEED}):\n{}",
            tally.failures.len(),
            tally.failures.join("\n")
        );
    });
}

/// The site rule's SQL and the group predicate agree with the rule on every
/// kind (BG11 part 6): an item of a kind other than content is denied to
/// every viewer the bypass does not admit (but a profile, below), by the Kind step and by
/// `access::sql::site_rule_sql` with the group predicate alike, whatever role
/// grant for content the viewer holds and whatever a group grants them;
/// content is decided as before. The items no one wrote are listed in a
/// public group whose outsiders may view, update and delete its content.
/// A profile (BG11 part 14) has a rule of its own, which those grants and that
/// group open nothing of: its person sees and writes it, `administer users`
/// does too, and `access user profiles` reads an active account's.
/// Each item is loaded through `Item::find_by_ids`, so its facts carry the
/// kind the database copied onto the row; the facts are gathered as
/// `check_access` gathers them, and `check_access` is asked too.
#[test]
fn the_site_rule_sql_agrees_with_the_rule_on_every_kind() {
    use trovato_kernel::access::ViewerFacts;
    use trovato_kernel::models::CreateItemType;

    run_test(async {
        // Its group type and items are on the whole site, which the main
        // agreement test lists.
        EVERY_ITEM.hold().await;
        let app = shared_app().await;
        let sfx = Uuid::now_v7().simple().to_string();
        let sfx = &sfx[sfx.len() - 10..];
        let made: Arc<Mutex<Vec<Uuid>>> = Arc::new(Mutex::new(Vec::new()));
        // A type of each kind the registry seeds: content, comment, tag, form
        // and profile, of which there is the installed type alone.
        let kinds: Vec<(String, i16)> = sqlx::query_as(
            "SELECT name, code FROM item_kind WHERE code BETWEEN 0 AND 4 ORDER BY code",
        )
        .fetch_all(&app.db)
        .await
        .expect("the kind registry");
        assert_eq!(kinds.len(), 5, "the five seeded kinds: {kinds:?}");
        let types: Vec<String> = kinds
            .iter()
            .map(|(_, code)| match code {
                4 => "profile".to_string(),
                _ => format!("b6k{code}{sfx}"),
            })
            .collect();
        let group_t = format!("b6gr{sfx}");
        {
            let db = app.db.clone();
            // The accounts take their profiles along.
            let mut all_types: Vec<String> =
                types.iter().filter(|t| *t != "profile").cloned().collect();
            all_types.push(group_t.clone());
            let made = made.clone();
            let registry = Arc::clone(app.state.content_types());
            let groups = app.state.groups().clone();
            let group_t = group_t.clone();
            defer_cleanup(move || async move {
                let mut failed = Vec::new();
                if let Err(e) = groups.delete_type(&group_t).await {
                    failed.push(format!("delete group type {group_t}: {e:#}"));
                }
                for t in &all_types {
                    registry.invalidate(t);
                }
                let users: Vec<Uuid> = made.lock().unwrap().clone();
                for sql in [
                    "DELETE FROM group_relationship WHERE group_id IN \
                     (SELECT id FROM item WHERE type = ANY($1)) OR (target_type = 'item' \
                     AND target_id IN (SELECT id FROM item WHERE type = ANY($1)))",
                    "DELETE FROM group_stats WHERE group_id IN \
                     (SELECT id FROM item WHERE type = ANY($1))",
                    "UPDATE item SET current_revision_id = NULL WHERE type = ANY($1)",
                    "DELETE FROM item_revision WHERE item_id IN \
                     (SELECT id FROM item WHERE type = ANY($1))",
                    "DELETE FROM item WHERE type = ANY($1)",
                    "DELETE FROM item_type WHERE type = ANY($1)",
                ] {
                    if let Err(e) = sqlx::query(sql).bind(&all_types).execute(&db).await {
                        failed.push(format!("{sql}: {e}"));
                    }
                }
                if let Err(e) = sqlx::query("DELETE FROM users WHERE id = ANY($1)")
                    .bind(&users)
                    .execute(&db)
                    .await
                {
                    failed.push(format!("delete users: {e}"));
                }
                let left: Result<i64, sqlx::Error> = sqlx::query_scalar(
                    "SELECT (SELECT COUNT(*) FROM item WHERE type = ANY($1)) \
                     + (SELECT COUNT(*) FROM item_type WHERE type = ANY($1)) \
                     + (SELECT COUNT(*) FROM group_type WHERE machine_name = ANY($1)) \
                     + (SELECT COUNT(*) FROM users WHERE id = ANY($2))",
                )
                .bind(&all_types)
                .bind(&users)
                .fetch_one(&db)
                .await;
                match left {
                    Ok(0) => {}
                    Ok(n) => failed.push(format!("{n} rows left behind")),
                    Err(e) => failed.push(format!("count leftovers: {e}")),
                }
                assert!(failed.is_empty(), "cleanup failed:\n{}", failed.join("\n"));
            });
        }
        for ((kind, _), t) in kinds.iter().zip(&types).filter(|(_, t)| *t != "profile") {
            ItemType::create(
                &app.db,
                CreateItemType {
                    type_name: t.clone(),
                    label: t.clone(),
                    description: None,
                    has_title: Some(true),
                    title_label: Some("Title".to_string()),
                    plugin: "core".to_string(),
                    settings: Some(serde_json::json!({ "fields": [] })),
                    kind: kind.clone(),
                },
            )
            .await
            .expect("create a type of this kind");
        }

        let author = real_user(app, &made).await;
        let now = chrono::Utc::now().timestamp();
        let mut ids = Vec::new();
        // An account has one profile: the viewers' own, two active accounts' and a
        // blocked one's.
        let (reader, writer) = (real_user(app, &made).await, real_user(app, &made).await);
        let blocked = real_user(app, &made).await;
        sqlx::query(
            "UPDATE users SET status = CASE WHEN id = $2 THEN 0 ELSE 1 END WHERE id = ANY($1)",
        )
        .bind(vec![author, reader, writer, blocked])
        .bind(blocked)
        .execute(&app.db)
        .await
        .expect("block one account");
        // A comment is on an item, here one nobody but the administrator may
        // view (a tag, which no rule opens), so it is closed to them all; the
        // comments are made last, when there is one.
        let mut hidden: Option<Uuid> = None;
        let comment_last = [0, 2, 3, 4, 1].map(|kind: usize| (kind, &types[kind]));
        for (kind, t) in comment_last {
            for status in [0_i16, 1] {
                for by in [author, Uuid::nil()] {
                    let by = match (kind, status, by.is_nil()) {
                        (4, 0, false) => reader,
                        (4, 0, true) => blocked,
                        (4, _, true) => writer,
                        _ => by,
                    };
                    let id = Uuid::now_v7();
                    sqlx::query(
                        "INSERT INTO item (id, type, title, status, author_id, created, changed, \
                         stage_id, fields, promote, sticky, host_id) \
                         VALUES ($1, $2, $3, $4, $5, $6, $6, $7, '{}'::jsonb, 0, 0, $8)",
                    )
                    .bind(id)
                    .bind(t)
                    .bind(format!("b6 {t}"))
                    .bind(status)
                    .bind(by)
                    .bind(now)
                    .bind(LIVE_STAGE_ID)
                    .bind(hidden.filter(|_| kind == 1))
                    .execute(&app.db)
                    .await
                    .expect("insert an item");
                    ids.push(id);
                    if kind == 2 {
                        hidden = Some(id);
                    }
                }
            }
        }
        let items = Item::find_by_ids(&app.db, &ids).await.expect("load items");
        assert_eq!(items.len(), ids.len());

        // A public group type governing every operation, whose outsiders
        // (anonymous or signed in) may view, update and delete its content
        // of every kind; the items no one wrote are listed in one group.
        let mut group_type = GroupType::new(&group_t, "B6 group", GroupVisibility::Public);
        group_type.content_types = types
            .iter()
            .map(|t| GroupContentType {
                item_type: t.clone(),
                cardinality: 1,
            })
            .collect();
        group_type.governs = vec!["view".into(), "update".into(), "delete".into()];
        group_type.roles = vec![role(
            "everyone",
            RoleScope::Outsider,
            &[ANON, AUTH],
            &[
                "view content",
                "view unpublished content",
                "update any content",
                "delete any content",
            ],
        )];
        // No service puts a profile in a group, so the rows that say one is are
        // written by hand: the rule must not go by them.
        let whole = serde_json::to_value(&group_type.content_types).unwrap();
        group_type
            .content_types
            .retain(|c| c.item_type != "profile");
        let groups = app.state.groups();
        groups
            .save_type(&group_type)
            .await
            .expect("save the group type");
        sqlx::query(
            "UPDATE group_type SET config = jsonb_set(config, '{content_types}', $2) \
             WHERE machine_name = $1",
        )
        .bind(&group_t)
        .bind(whole)
        .execute(&app.db)
        .await
        .expect("list profiles in the group type");
        app.state.items().group_rules().reload().await.unwrap();
        let group = groups
            .create_group(
                &group_t,
                "b6 group",
                1,
                &UserContext::administrator(author, Vec::new()),
            )
            .await
            .expect("create the group")
            .id;
        let mut grouped = BTreeSet::new();
        // Every profile but the viewers' own is listed too.
        let listed = |i: &&Item| i.author_id.is_nil() || (i.kind == 4 && i.author_id != author);
        let (profiles, others): (Vec<_>, Vec<_>) =
            items.iter().filter(listed).partition(|i| i.kind == 4);
        for item in others {
            groups
                .add_content(group, item.id)
                .await
                .expect("list the item in the group");
            grouped.insert(item.id);
        }
        for profile in profiles {
            let listed = sqlx::query(
                "INSERT INTO group_relationship SELECT (jsonb_populate_record(r, \
                 jsonb_build_object('id', gen_random_uuid(), 'target_id', $2::uuid))).* \
                 FROM group_relationship r WHERE group_id = $1 AND kind = 'content' LIMIT 1",
            )
            .bind(group)
            .bind(profile.id)
            .execute(&app.db)
            .await
            .expect("list the profile in the group");
            assert_eq!(listed.rows_affected(), 1);
            grouped.insert(profile.id);
        }

        let perms = |p: &[&str]| p.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut anonymous = UserContext::anonymous();
        anonymous.permissions = perms(&["access content"]);
        let mut viewers = vec![
            ("anonymous, access content", anonymous),
            (
                "view any content",
                UserContext::authenticated(
                    author,
                    perms(&[
                        "access content",
                        "view any content",
                        "view own unpublished content",
                    ]),
                )
                .with_roles(vec![AUTH.to_string()]),
            ),
            (
                "edit and delete any content",
                UserContext::authenticated(
                    author,
                    perms(&[
                        "edit any content",
                        "update any content",
                        "delete any content",
                    ]),
                )
                .with_roles(vec![AUTH.to_string()]),
            ),
            (
                "own content",
                UserContext::authenticated(
                    author,
                    perms(&["view own content", "edit own content", "delete own content"]),
                )
                .with_roles(vec![AUTH.to_string()]),
            ),
            (
                "bypass group access",
                UserContext::authenticated(
                    author,
                    perms(&["access content", "view any content", "bypass group access"]),
                )
                .with_roles(vec![AUTH.to_string()]),
            ),
        ];
        // `{op} any {type}`, `{op} {type} content` and `{op} own {type}` for
        // every type.
        let mut typed = Vec::new();
        for t in &types {
            for op in ["view", "edit", "update", "delete"] {
                typed.push(format!("{op} any {t}"));
                typed.push(format!("{op} {t} content"));
                typed.push(format!("{op} own {t}"));
            }
        }
        viewers.push((
            "every type grant",
            UserContext::authenticated(author, typed).with_roles(vec![AUTH.to_string()]),
        ));
        viewers.push((
            "the administrator",
            UserContext::administrator(author, Vec::new()),
        ));
        let mut visitor = UserContext::anonymous();
        visitor.permissions = perms(&["access user profiles"]);
        viewers.push(("a visitor who reads profiles", visitor));
        for permission in ["access user profiles", "administer users"] {
            viewers.push((
                permission,
                UserContext::authenticated(author, perms(&[permission]))
                    .with_roles(vec![AUTH.to_string()]),
            ));
        }

        let service = app.state.items();
        let mut failures = Vec::new();
        let mut checked = 0;
        let mut allowed_content = 0;
        let mut allowed_profiles = 0;
        for (name, ctx) in &viewers {
            let viewer = ViewerFacts::of(ctx);
            for op in ["view", "edit", "update", "delete"] {
                let site = trovato_kernel::access::sql::site_rule_sql(&viewer, op, &[], "$2");
                // A governed row by the group predicate, an ungoverned one by
                // the site rule, as listings combine them.
                let rule = match service
                    .group_rules()
                    .predicate_expr(op, ctx, None)
                    .await
                    .expect("group predicate")
                {
                    Some(group) => group.deciding_governed_rows(site.as_sql()),
                    None => format!("({})", site.as_sql()),
                };
                // Profiles are listed by a part of their own, which no group
                // decides, where a listing asks for them.
                let rule = match site.profile_sql() {
                    Some((profiles, _)) => format!("({rule} OR {profiles})"),
                    None => rule,
                };
                let admitted: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
                    "SELECT id FROM item WHERE id = ANY($1) AND {rule} \
                     AND $2::uuid IS NOT DISTINCT FROM $2"
                )))
                .bind(&ids)
                .bind(ctx.id)
                .fetch_all(&app.db)
                .await
                .expect("run the site rule");
                let admitted: BTreeSet<Uuid> = admitted.into_iter().collect();
                for item in &items {
                    let facts = service
                        .access_facts(item, op, ctx)
                        .await
                        .expect("gather the facts");
                    let decided = decide_item_access(&facts);
                    let checked_access = service
                        .check_access(item, op, ctx)
                        .await
                        .expect("check_access");
                    let kind_code = kinds
                        .iter()
                        .zip(&types)
                        .find(|(_, t)| **t == item.item_type)
                        .map(|((_, code), _)| *code)
                        .expect("a type of the test");
                    if facts.item.kind != kind_code {
                        failures.push(format!(
                            "{}: loaded with kind {}, the row's kind is {kind_code}",
                            item.item_type, facts.item.kind
                        ));
                    }
                    // The bypass needs no predicate: an administrator's
                    // listings run without the site rule.
                    let sql_allows = ctx.is_admin() || admitted.contains(&item.id);
                    if sql_allows != decided.allowed || checked_access != decided.allowed {
                        failures.push(format!(
                            "{name}, {op} on kind {kind_code} (status {}, own {}, grouped {}): \
                             rule {decided:?}, SQL {sql_allows}, check_access {checked_access}",
                            item.status,
                            item.author_id == author,
                            grouped.contains(&item.id)
                        ));
                    }
                    if kind_code == 4 && !ctx.is_admin() {
                        let opens = (ctx.authenticated && item.author_id == author)
                            || *name == "administer users"
                            || (op == "view"
                                && item.author_id != blocked
                                && ctx.permissions.iter().any(|p| p == "access user profiles"));
                        if decided.allowed != opens {
                            failures.push(format!(
                                "{name}, {op} on a profile: {decided:?}, expected {opens}"
                            ));
                        }
                        allowed_profiles += usize::from(decided.allowed);
                    } else if kind_code != 0 && !ctx.is_admin() && decided.allowed {
                        failures.push(format!(
                            "{name}, {op}: an item of kind {kind_code} was allowed ({decided:?})"
                        ));
                    }
                    if kind_code == 0 && !ctx.is_admin() && decided.allowed {
                        allowed_content += 1;
                    }
                    checked += 1;
                }
            }
        }
        assert_eq!(checked, viewers.len() * 4 * items.len());
        // Content is still allowed where a grant reaches it, so the agreement
        // is not won by denying everything; the group's grant among them.
        assert!(allowed_content > 0, "no content item was allowed to anyone");
        assert!(allowed_profiles > 0, "no profile was allowed to anyone");
        let listed_content = items
            .iter()
            .find(|i| i.kind == 0 && i.author_id.is_nil() && i.status == 0)
            .expect("an unpublished content item in the group");
        assert!(
            service
                .check_access(listed_content, "update", &viewers[0].1)
                .await
                .expect("check_access")
                || service
                    .check_access(listed_content, "update", &viewers[3].1)
                    .await
                    .expect("check_access"),
            "the group lets its outsiders update its content"
        );
        assert!(
            failures.is_empty(),
            "{} disagreements over kinds:\n{}",
            failures.len(),
            failures.join("\n")
        );
    });
}
