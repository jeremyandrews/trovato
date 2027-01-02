#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Group import and export (B298e).
//!
//! `trovato import` takes group types, groups, memberships with roles and
//! states, open invitations and content relationships; `trovato export
//! groups` writes the same records. These tests hold the pair to the goal:
//! a seeded site (three types, a private group, every membership state,
//! individual roles, content in two groups) exported, its groups removed and
//! the file imported reproduces every row; a rerun changes nothing; a record
//! that breaks `max_members` or a cardinality fails its line and writes
//! nothing; and the group rule source still agrees with itself on the
//! imported site (the check B298a's matrix makes, over the imported rows).
//!
//! Every row the tests make is removed by a cleanup registered where it is
//! made, and the last one to run counts what is left.
//!
//! Requires Postgres + Redis (the shared `TestApp`).

mod common;

use common::{defer_cleanup, run_test, shared_app};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};
use trovato_kernel::group::{
    GroupContentType, GroupDecision, GroupRole, GroupType, GroupVisibility, JoinPolicy,
    MemberState, RoleScope,
};
use trovato_kernel::import::{ImportFailed, ImportReport, export_groups, import};
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, Item};
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const AUTH: &str = "authenticated";
const ANON: &str = "anonymous";
const OPS: [&str; 3] = ["view", "update", "delete"];

fn role(name: &str, scope: RoleScope, site: &[&str], admin: bool, perms: &[&str]) -> GroupRole {
    GroupRole {
        name: name.to_string(),
        label: name.to_string(),
        scope,
        site_roles: site.iter().map(|s| s.to_string()).collect(),
        admin,
        permissions: perms.iter().map(|s| s.to_string()).collect(),
    }
}

async fn run_import(
    app: &common::TestApp,
    lines: &[Value],
    dry_run: bool,
) -> anyhow::Result<ImportReport> {
    let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
    import(&app.state, text.as_bytes(), dry_run).await
}

/// What a run of tests made, to be removed and counted at the end.
#[derive(Default)]
struct Made {
    users: Vec<Uuid>,
    types: Vec<String>,
    /// Items the test made, noted when made: earlier cleanups delete them, so
    /// the final count cannot find them by title.
    items: Vec<Uuid>,
}

/// Register the cleanup that runs after every other one (it is registered
/// first): delete the types, then count what is left.
fn final_cleanup(app: &common::TestApp, marker: &str, made: Arc<Mutex<Made>>) {
    let db = app.db.clone();
    let groups = app.state.groups().clone();
    let marker = marker.to_string();
    defer_cleanup(move || async move {
        let (users, types, noted) = {
            let m = made.lock().unwrap();
            (m.users.clone(), m.types.clone(), m.items.clone())
        };
        let mut failed: Vec<String> = Vec::new();
        let like = format!("%{marker}%");
        let mut ids: Vec<Uuid> = match sqlx::query_scalar("SELECT id FROM item WHERE title LIKE $1")
            .bind(&like)
            .fetch_all(&db)
            .await
        {
            Ok(ids) => ids,
            Err(e) => {
                failed.push(format!("list items: {e}"));
                Vec::new()
            }
        };
        ids.extend(noted);
        for t in &types {
            if let Err(e) = groups.delete_type(t).await {
                failed.push(format!("delete group type {t}: {e:#}"));
            }
        }
        if let Err(e) = sqlx::query("DELETE FROM item WHERE id = ANY($1)")
            .bind(&ids)
            .execute(&db)
            .await
        {
            failed.push(format!("delete items: {e}"));
        }
        for t in &types {
            if let Err(e) = common::remove_type(&db, t).await {
                failed.push(format!("delete item type {t}: {e:#}"));
            }
        }
        let left: Result<Vec<(String, i64)>, sqlx::Error> = sqlx::query_as(
            "SELECT 'item', COUNT(*) FROM item WHERE title LIKE $1 OR id = ANY($2) \
               OR type = ANY($3) \
             UNION ALL SELECT 'item_type', COUNT(*) FROM item_type WHERE type = ANY($3) \
             UNION ALL SELECT 'group_type', COUNT(*) FROM group_type \
               WHERE machine_name = ANY($3) \
             UNION ALL SELECT 'group_relationship', COUNT(*) FROM group_relationship \
               WHERE group_id = ANY($2) OR target_id = ANY($2) OR target_id = ANY($4) \
             UNION ALL SELECT 'group_membership_role', COUNT(*) \
               FROM group_membership_role r \
               JOIN group_relationship gr ON gr.id = r.relationship_id \
               WHERE gr.group_id = ANY($2) OR gr.target_id = ANY($4) \
             UNION ALL SELECT 'group_stats', COUNT(*) FROM group_stats WHERE group_id = ANY($2) \
             UNION ALL SELECT 'users', COUNT(*) FROM users WHERE id = ANY($4)",
        )
        .bind(&like)
        .bind(&ids)
        .bind(&types)
        .bind(&users)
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
            "the group import test's cleanup failed:\n{}",
            failed.join("\n")
        );
    });
}

/// A real `users` row, deleted (with the items it authored) at cleanup.
async fn real_user(app: &common::TestApp, made: &Arc<Mutex<Made>>) -> Uuid {
    let id = Uuid::now_v7();
    let name = format!("b298eu{}", id.simple());
    sqlx::query("INSERT INTO users (id, name, pass, mail) VALUES ($1, $2, '', $3)")
        .bind(id)
        .bind(&name)
        .bind(format!("{name}@example.invalid"))
        .execute(&app.db)
        .await
        .expect("insert user");
    made.lock().unwrap().users.push(id);
    let db = app.db.clone();
    defer_cleanup(move || async move {
        for sql in [
            // Relationships first: one statement deleting a group and the
            // content in it would update the counts of a group it is deleting.
            "DELETE FROM group_relationship WHERE group_id IN \
             (SELECT id FROM item WHERE author_id = $1) \
             OR target_id IN (SELECT id FROM item WHERE author_id = $1) OR target_id = $1",
            "DELETE FROM item WHERE author_id = $1",
            "DELETE FROM users WHERE id = $1",
        ] {
            if let Err(e) = sqlx::query(sql).bind(id).execute(&db).await {
                eprintln!("cleanup `{sql}` failed: {e}");
            }
        }
    });
    id
}

async fn make_doc(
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
                fields: Some(json!({})),
                stage_id: Some(LIVE_STAGE_ID),
                language: Some("en".to_string()),
                log: Some("B298e import test".to_string()),
            },
            &admin,
        )
        .await
        .expect("create item")
        .id
}

/// Every relationship row of `groups`, its roles and its group's counts, as
/// text, so two snapshots compare for equality. `last_activity` is left out:
/// it is when the counts last moved, not part of what a group holds.
async fn snapshot(app: &common::TestApp, groups: &[Uuid]) -> Vec<String> {
    let rows: Vec<(
        Uuid,
        Uuid,
        String,
        Uuid,
        String,
        String,
        i64,
        String,
        String,
    )> = sqlx::query_as(
        "SELECT r.id, r.group_id, r.kind, r.target_id, COALESCE(r.owner_id::text, ''), \
             r.state, r.created, r.data::text, \
             COALESCE((SELECT string_agg(role, ',' ORDER BY role) \
                       FROM group_membership_role WHERE relationship_id = r.id), '') \
             FROM group_relationship r WHERE r.group_id = ANY($1) ORDER BY r.id",
    )
    .bind(groups)
    .fetch_all(&app.db)
    .await
    .expect("snapshot rows");
    let mut out: Vec<String> = rows
        .into_iter()
        .map(|r| {
            format!(
                "rel {} {} {} {} {} {} {} {} {}",
                r.0, r.1, r.2, r.3, r.4, r.5, r.6, r.7, r.8
            )
        })
        .collect();
    let stats: Vec<(Uuid, i32, i32)> = sqlx::query_as(
        "SELECT group_id, member_count, content_count FROM group_stats \
         WHERE group_id = ANY($1) ORDER BY group_id",
    )
    .bind(groups)
    .fetch_all(&app.db)
    .await
    .expect("snapshot stats");
    out.extend(
        stats
            .into_iter()
            .map(|s| format!("stats {} {} {}", s.0, s.1, s.2)),
    );
    out
}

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

#[test]
fn group_export_then_import_is_lossless_and_idempotent() {
    run_test(async {
        let app = shared_app().await;
        let sfx = Uuid::now_v7().simple().to_string();
        let sfx = &sfx[sfx.len() - 10..];
        let marker = format!("B298eRT{sfx}");
        let doc = format!("b298edoc{sfx}");
        let pub_t = format!("b298epub{sfx}");
        let priv_t = format!("b298epriv{sfx}");
        let club_t = format!("b298eclub{sfx}");
        let made = Arc::new(Mutex::new(Made {
            users: vec![],
            types: vec![doc.clone(), pub_t.clone(), priv_t.clone(), club_t.clone()],
            items: vec![],
        }));
        final_cleanup(app, &marker, made.clone());

        app.state
            .content_types()
            .create(&doc, "B298e doc", None, json!({ "fields": [] }))
            .await
            .expect("create doc type");
        let two = vec![GroupContentType {
            item_type: doc.clone(),
            cardinality: 2,
        }];

        let mut pub_type = GroupType::new(&pub_t, "Public", GroupVisibility::Public);
        pub_type.creator_membership = false;
        pub_type.content_types = two.clone();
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
        priv_type.creator_membership = false;
        priv_type.join_policy = JoinPolicy::Invite;
        priv_type.max_members = Some(3);
        priv_type.invite_expiry_days = 30;
        priv_type.content_types = two.clone();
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
        club_type.creator_membership = false;
        club_type.join_policy = JoinPolicy::Request;
        club_type.governs = vec!["view".to_string()];
        club_type.content_types = vec![GroupContentType {
            item_type: doc.clone(),
            cardinality: 1,
        }];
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
        let groups = app.state.groups();
        for t in [&pub_type, &priv_type, &club_type] {
            groups.save_type(t).await.expect("save group type");
        }

        let creator = real_user(app, &made).await;
        let (ins, ed, mgr, pend, inv, exp, out) = (
            real_user(app, &made).await,
            real_user(app, &made).await,
            real_user(app, &made).await,
            real_user(app, &made).await,
            real_user(app, &made).await,
            real_user(app, &made).await,
            real_user(app, &made).await,
        );
        let boss = UserContext::administrator(creator, vec![]);
        let a1 = groups
            .create_group(&pub_t, &format!("{marker} A1"), 1, &boss)
            .await
            .expect("A1")
            .id;
        let b1 = groups
            .create_group(&priv_t, &format!("{marker} B1"), 1, &boss)
            .await
            .expect("B1")
            .id;
        let b2 = groups
            .create_group(&priv_t, &format!("{marker} B2"), 1, &boss)
            .await
            .expect("B2")
            .id;
        let c1 = groups
            .create_group(&club_t, &format!("{marker} C1"), 0, &boss)
            .await
            .expect("C1")
            .id;
        let group_ids = vec![a1, b1, b2, c1];
        made.lock().unwrap().items.extend(group_ids.clone());

        let d1 = make_doc(app, &doc, format!("{marker} d1 two groups"), creator, 1).await;
        let d2 = make_doc(app, &doc, format!("{marker} d2"), creator, 1).await;
        let d3 = make_doc(app, &doc, format!("{marker} d3"), creator, 1).await;
        let d4 = make_doc(app, &doc, format!("{marker} d4 draft"), creator, 0).await;
        made.lock().unwrap().items.extend([d1, d2, d3, d4]);
        for (g, i) in [(a1, d1), (b1, d1), (b1, d2), (c1, d3), (a1, d4)] {
            groups.add_content(g, i).await.expect("add content");
        }
        for g in [a1, b1, c1] {
            groups
                .add_member(g, ins, MemberState::Active)
                .await
                .expect("ins");
        }
        groups
            .add_member(b1, ed, MemberState::Active)
            .await
            .expect("ed");
        groups
            .set_individual_roles(b1, ed, &["editor".to_string()])
            .await
            .expect("ed role");
        groups
            .add_member(b2, mgr, MemberState::Active)
            .await
            .expect("mgr");
        groups
            .set_individual_roles(b2, mgr, &["manager".to_string(), "editor".to_string()])
            .await
            .expect("mgr roles");
        for g in [a1, b1] {
            groups
                .add_member(g, pend, MemberState::Pending)
                .await
                .expect("pending");
        }
        // Invitations, written as the invite flow writes them (without its
        // mail): one open, one already expired.
        let now = chrono::Utc::now().timestamp();
        for (g, user, expires) in [(b1, inv, now + 86_400), (b2, exp, now - 60)] {
            sqlx::query(
                "INSERT INTO group_relationship \
                 (id, group_id, kind, target_type, target_id, owner_id, state, created, data) \
                 VALUES ($1, $2, 'member', 'user', $3, $4, 'invited', $5, $6)",
            )
            .bind(Uuid::now_v7())
            .bind(g)
            .bind(user)
            .bind(creator)
            .bind(now - 3600)
            .bind(json!({ "expires": expires, "invited_by": creator }))
            .execute(&app.db)
            .await
            .expect("invitation");
        }
        let before = snapshot(app, &group_ids).await;

        // Export, keeping this test's records out of whatever else the
        // shared database holds.
        let types_ours: BTreeSet<&str> = [pub_t.as_str(), priv_t.as_str(), club_t.as_str()].into();
        let groups_ours: BTreeSet<String> = group_ids.iter().map(|g| g.to_string()).collect();
        let exported: Vec<Value> = export_groups(&app.db)
            .await
            .expect("export")
            .into_iter()
            .filter(|r| match r["type"].as_str().unwrap() {
                "grouptype" => types_ours.contains(r["machine_name"].as_str().unwrap()),
                "item" => groups_ours.contains(r["id"].as_str().unwrap()),
                _ => groups_ours.contains(r["group_id"].as_str().unwrap()),
            })
            .collect();
        let count = |t: &str| exported.iter().filter(|r| r["type"] == t).count();
        assert_eq!(count("grouptype"), 3);
        assert_eq!(count("item"), 4);
        assert_eq!(
            count("membership"),
            8 - 1,
            "seven memberships; invitations are apart"
        );
        assert_eq!(
            count("invitation"),
            1,
            "the expired invitation does not travel"
        );
        assert_eq!(count("relationship"), 5);
        let roles_exported: BTreeSet<String> = exported
            .iter()
            .filter(|r| r["type"] == "membership")
            .flat_map(|r| r["roles"].as_array().unwrap().iter().map(|v| v.to_string()))
            .collect();
        assert_eq!(
            roles_exported.len(),
            2,
            "editor and manager: {roles_exported:?}"
        );
        assert!(
            exported
                .iter()
                .any(|r| r["type"] == "membership" && r["state"] == "pending")
        );

        // Take the groups off the site: the types (with their relationships
        // and counts) and the group items themselves.
        for t in [&pub_t, &priv_t, &club_t] {
            groups.delete_type(t).await.expect("delete type");
        }
        sqlx::query("UPDATE item SET current_revision_id = NULL WHERE id = ANY($1)")
            .bind(&group_ids)
            .execute(&app.db)
            .await
            .unwrap();
        sqlx::query("DELETE FROM item_revision WHERE item_id = ANY($1)")
            .bind(&group_ids)
            .execute(&app.db)
            .await
            .unwrap();
        sqlx::query("DELETE FROM item WHERE id = ANY($1)")
            .bind(&group_ids)
            .execute(&app.db)
            .await
            .unwrap();
        assert!(
            snapshot(app, &group_ids).await.is_empty(),
            "the groups are gone"
        );

        // Import into the emptied site.
        let report = run_import(app, &exported, false).await.expect("import");
        assert_eq!(report.of("grouptype").created, 3);
        assert_eq!(report.of("item").created, 4);
        assert_eq!(report.of("membership").created, 7);
        assert_eq!(report.of("invitation").created, 1);
        assert_eq!(report.of("relationship").created, 5);
        let mut expected = before.clone();
        // The expired invitation is the one row the export leaves behind.
        expected.retain(|row| !row.contains(&format!(" {exp} ")));
        let mut after = snapshot(app, &group_ids).await;
        // Counts are not touched by that row (it is not active).
        after.sort();
        expected.sort();
        assert_eq!(
            after, expected,
            "every group, member, role and relationship came back"
        );

        // A rerun writes nothing.
        let again = run_import(app, &exported, false).await.expect("rerun");
        assert_eq!(again.changes(), 0, "{:?}", again.counts);
        assert_eq!(again.of("membership").unchanged, 7);
        let mut rerun = snapshot(app, &group_ids).await;
        rerun.sort();
        assert_eq!(rerun, expected);

        // One changed record is one change: a role added.
        let mut edited = exported.clone();
        let editor = edited
            .iter_mut()
            .find(|r| {
                r["type"] == "membership"
                    && r["user_id"] == json!(ins)
                    && r["group_id"] == json!(b1)
            })
            .expect("ins in B1");
        editor["roles"] = json!(["editor"]);
        let changed = run_import(app, &edited, false).await.expect("edited");
        assert_eq!(changed.changes(), 1, "{:?}", changed.counts);
        assert_eq!(
            groups.individual_roles(b1, ins).await.unwrap(),
            vec!["editor"]
        );

        // Stats follow the rows.
        let stats = groups.stats(b1).await.unwrap().unwrap();
        assert_eq!((stats.member_count, stats.content_count), (2, 2));

        // The rule source agrees with itself on the imported site.
        let auth = |id: Uuid| {
            UserContext::authenticated(
                id,
                vec![
                    "access content".to_string(),
                    "update any content".to_string(),
                ],
            )
            .with_roles(vec![AUTH.to_string()])
        };
        let mut anonymous = UserContext::anonymous();
        anonymous.permissions = vec!["access content".to_string()];
        let users: Vec<(&str, UserContext)> = vec![
            ("anonymous", anonymous),
            ("outsider", auth(out)),
            ("insider", auth(ins)),
            ("individual", auth(ed)),
            ("manager", auth(mgr)),
            ("pending", auth(pend)),
            ("invited", auth(inv)),
        ];
        let all: Vec<Uuid> = vec![a1, b1, b2, c1, d1, d2, d3, d4];
        let mut loaded = Vec::new();
        for id in &all {
            loaded.push(Item::find_by_id(&app.db, *id).await.unwrap().unwrap());
        }
        let mut failures = Vec::new();
        let mut cells = 0;
        for (name, user) in &users {
            for op in OPS {
                let sql = predicate_ids(app, user, op, &all).await;
                for item in &loaded {
                    cells += 1;
                    let decision = groups.decide(item, op, user).await.expect("decide");
                    if (decision != GroupDecision::Deny) != sql.contains(&item.id) {
                        failures.push(format!(
                            "{name} {op} {}: {decision:?} vs predicate",
                            item.title
                        ));
                    }
                }
            }
        }
        assert!(
            failures.is_empty(),
            "disagreements:\n{}",
            failures.join("\n")
        );
        assert_eq!(cells, 7 * 3 * 8);
        // Pinned: a private group is shut to an outsider and open to a member.
        let b1_item = &loaded[1];
        let outsider = &users[1].1;
        let insider = &users[2].1;
        assert_eq!(
            groups.decide(b1_item, "view", outsider).await.unwrap(),
            GroupDecision::Deny
        );
        assert_ne!(
            groups.decide(b1_item, "view", insider).await.unwrap(),
            GroupDecision::Deny
        );
    });
}

#[test]
fn group_import_reports_violations_and_keeps_nothing() {
    run_test(async {
        let app = shared_app().await;
        let sfx = Uuid::now_v7().simple().to_string();
        let sfx = &sfx[sfx.len() - 10..];
        let marker = format!("B298eV{sfx}");
        let doc = format!("b298evdoc{sfx}");
        let team = format!("b298evteam{sfx}");
        let made = Arc::new(Mutex::new(Made {
            users: vec![],
            types: vec![doc.clone(), team.clone()],
            items: vec![],
        }));
        final_cleanup(app, &marker, made.clone());
        for (t, label) in [(&doc, "doc"), (&team, "team")] {
            app.state
                .content_types()
                .create(t, label, None, json!({ "fields": [] }))
                .await
                .expect("item type");
        }
        let author = real_user(app, &made).await;
        let (u1, u2) = (real_user(app, &made).await, real_user(app, &made).await);
        let (g1, g2, d1) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        made.lock().unwrap().items.extend([g1, g2, d1]);
        let item = |id: Uuid, ty: &str, title: &str| {
            json!({
                "type": "item", "id": id, "item_type": ty, "title": format!("{marker} {title}"),
                "author_id": author, "created": 1_500_000_000, "changed": 1_500_000_000,
            })
        };
        let team_type = json!({
            "type": "grouptype", "machine_name": team, "label": "Team", "max_members": 1,
            "content_types": [{ "item_type": doc, "cardinality": 1 }],
            "roles": [
                { "name": "lead", "label": "Lead", "scope": "individual", "permissions": ["update group"] },
                { "name": "everyone", "label": "Everyone", "scope": "insider", "site_roles": ["authenticated"] },
            ],
        });
        let setup = vec![
            team_type.clone(),
            item(g1, &team, "g1"),
            item(g2, &team, "g2"),
            item(d1, &doc, "d1"),
        ];
        let report = run_import(app, &setup, false).await.expect("setup");
        assert_eq!(report.of("grouptype").created, 1);
        let stats = app
            .state
            .groups()
            .stats(g1)
            .await
            .unwrap()
            .expect("a group starts with counts");
        assert_eq!((stats.member_count, stats.content_count), (0, 0));

        let member = |id: Uuid, group: Uuid, user: Uuid, state: &str| {
            json!({ "type": "membership", "id": id, "group_id": group, "user_id": user,
                    "state": state, "created": 1_500_000_100 })
        };
        let rows = |app: &common::TestApp| {
            let db = app.db.clone();
            async move {
                sqlx::query_scalar::<_, i64>(
                    "SELECT COUNT(*) FROM group_relationship WHERE group_id = ANY($1)",
                )
                .bind(vec![g1, g2])
                .fetch_one(&db)
                .await
                .unwrap()
            }
        };

        // max_members: the second active member is one too many, and the
        // first, valid line is not kept.
        let over = vec![
            member(Uuid::now_v7(), g1, u1, "active"),
            member(Uuid::now_v7(), g1, u2, "active"),
        ];
        let err = run_import(app, &over, false)
            .await
            .expect_err("over the limit");
        let failed = err.downcast_ref::<ImportFailed>().expect("an ImportFailed");
        assert_eq!(failed.line, 2, "{failed}");
        assert!(failed.message.contains("max_members"), "{failed}");
        assert_eq!(rows(app).await, 0, "nothing written");

        // A pending request does not count against the limit.
        let fine = vec![
            member(Uuid::now_v7(), g1, u1, "active"),
            member(Uuid::now_v7(), g1, u2, "pending"),
        ];
        run_import(app, &fine, false)
            .await
            .expect("pending is not an active member");
        let s = app.state.groups().stats(g1).await.unwrap().unwrap();
        assert_eq!(s.member_count, 1);

        // Cardinality: one group of this type per doc.
        let rel = |g: Uuid| {
            json!({ "type": "relationship", "id": Uuid::now_v7(), "group_id": g,
                                    "item_id": d1, "created": 1_500_000_200 })
        };
        let twice = vec![rel(g1), rel(g2)];
        let err = run_import(app, &twice, false)
            .await
            .expect_err("over the cardinality");
        let failed = err.downcast_ref::<ImportFailed>().unwrap();
        assert_eq!(failed.line, 2, "{failed}");
        assert!(failed.message.contains("cardinality"), "{failed}");
        assert_eq!(rows(app).await, 2, "only the first import's rows");

        // A role the type does not have, a state that is another record, a
        // misspelt key, and a doc in a group it was not written for.
        let mut bad_role = member(Uuid::now_v7(), g2, u1, "active");
        bad_role["roles"] = json!(["everyone"]);
        let mut bad_key = member(Uuid::now_v7(), g2, u1, "active");
        bad_key["rols"] = json!([]);
        for (record, needle) in [
            (bad_role, "individual role"),
            (member(Uuid::now_v7(), g2, u1, "invited"), "invitation"),
            (bad_key, "rols"),
            (member(Uuid::now_v7(), d1, u1, "active"), "not a group"),
        ] {
            let err = run_import(app, &[record], false)
                .await
                .expect_err("refused");
            assert!(
                format!("{err:#}").contains(needle),
                "{err:#} should mention {needle}"
            );
        }

        // Importing the first file again changes nothing, and a dry run of a
        // change writes nothing either.
        let once = run_import(app, &fine, false).await.expect("rerun");
        assert_eq!(once.changes(), 0, "{:?}", once.counts);
        let mut changed = fine.clone();
        changed[1] = member(
            changed[1]["id"].as_str().unwrap().parse().unwrap(),
            g1,
            u2,
            "pending",
        );
        changed[1]["roles"] = json!(["lead"]);
        let dry = run_import(app, &changed, true).await.expect("dry run");
        assert_eq!(dry.of("membership").updated, 1);
        assert!(
            app.state
                .groups()
                .individual_roles(g1, u2)
                .await
                .unwrap()
                .is_empty()
        );

        // A group type that drops a content type still in a group is refused.
        let mut dropped = team_type.clone();
        dropped["content_types"] = json!([]);
        run_import(app, &[rel(g1)], false).await.expect("doc in g1");
        let err = run_import(app, &[dropped], false)
            .await
            .expect_err("in use");
        assert!(format!("{err:#}").contains("still in groups"), "{err:#}");

        // The main site's type is not a site's to change: a run scoped to a site
        // finds neither it nor its item type and leaves the stored type alone.
        let mut loosened = team_type.clone();
        loosened["max_members"] = json!(5);
        let err = trovato_kernel::tenant_scope::scope(
            trovato_kernel::tenant_scope::Scope {
                tenant: Uuid::now_v7(),
                network_host: false,
            },
            run_import(app, &[loosened], false),
        )
        .await
        .expect_err("the site has no item type of the name");
        assert!(
            format!("{err:#}").contains("which the site does not have"),
            "{err:#}"
        );
        let stored: serde_json::Value =
            sqlx::query_scalar("SELECT config FROM group_type WHERE machine_name = $1")
                .bind(&team)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(stored["max_members"], json!(1));

        // A type record may not lower a limit below what is stored: g1 holds
        // one active member and d1 sits in one group.
        let mut tight = team_type.clone();
        tight["max_members"] = json!(0);
        let err = run_import(app, &[tight], false)
            .await
            .expect_err("members over the new limit");
        assert!(format!("{err:#}").contains("max_members"), "{err:#}");
        run_import(app, &[rel(g2)], false)
            .await
            .expect_err("d1 is in g1 already, cardinality 1");
        let mut roomy = team_type.clone();
        roomy["content_types"] = json!([{ "item_type": doc, "cardinality": 2 }]);
        run_import(app, std::slice::from_ref(&roomy), false)
            .await
            .expect("raise cardinality");
        run_import(app, &[rel(g2)], false).await.expect("d1 in g2");
        let err = run_import(app, std::slice::from_ref(&team_type), false)
            .await
            .expect_err("d1 is in two groups");
        assert!(format!("{err:#}").contains("cardinality"), "{err:#}");

        // A count that drifted is repaired by the same file, and the run
        // reports it as a change instead of rolling the repair back.
        sqlx::query("UPDATE group_stats SET member_count = 9 WHERE group_id = $1")
            .bind(g1)
            .execute(&app.db)
            .await
            .unwrap();
        let repaired = run_import(app, &fine, false).await.expect("repair");
        assert!(repaired.changes() > 0, "{:?}", repaired.counts);
        let s = app.state.groups().stats(g1).await.unwrap().unwrap();
        assert_eq!(s.member_count, 1);
    });
}
