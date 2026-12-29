#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Group membership flows (B298c), end to end against the group service and
//! the `group-api` host calls:
//!
//! - each join policy: open, request, invite and closed;
//! - invitation expiry, by accepting late and by the sweep;
//! - races: many approvals of one request, and an accept against a decline,
//!   have exactly one winner and one count;
//! - `max_members` on every path that makes a member active;
//! - content created in a group in one transaction: a failed save leaves no
//!   relationship;
//! - the host calls, as the acting user;
//! - mail goes through the mail queue, in the flow's own transaction.
//!
//! Every test registers its cleanup where it creates the thing, and the
//! cleanup proves nothing was left (groups, memberships, queued mail).
//! Requires Postgres + Redis.

mod common;

use common::smtp_sink::SmtpSink;
use common::{TestApp, defer_cleanup, run_test};
use std::sync::{Arc, Mutex};
use trovato_kernel::group::{
    GroupContentType, GroupError, GroupRole, GroupType, GroupVisibility, JoinPolicy, MemberState,
    RoleScope,
};
use trovato_kernel::host::group as host_group;
use trovato_kernel::models::ItemType;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const AUTH: &str = "authenticated";

struct Fixture {
    app: &'static TestApp,
    group_type: String,
    doc: String,
    marker: String,
    users: Arc<Mutex<Vec<Uuid>>>,
}

fn role(name: &str, scope: RoleScope, admin: bool, perms: &[&str]) -> GroupRole {
    GroupRole {
        name: name.to_string(),
        label: name.to_string(),
        scope,
        site_roles: if scope == RoleScope::Individual {
            vec![]
        } else {
            vec![AUTH.to_string()]
        },
        admin,
        permissions: perms.iter().map(|s| s.to_string()).collect(),
    }
}

fn group_type(f: &Fixture, policy: JoinPolicy, max: Option<u32>) -> GroupType {
    let mut t = GroupType::new(&f.group_type, "B298c team", GroupVisibility::Public);
    t.join_policy = policy;
    t.max_members = max;
    t.creator_roles = vec!["manager".to_string()];
    t.content_types = vec![GroupContentType {
        item_type: f.doc.clone(),
        cardinality: 1,
    }];
    t.roles = vec![
        role(
            "visitor",
            RoleScope::Outsider,
            false,
            &["view group", "view content"],
        ),
        role(
            "member",
            RoleScope::Insider,
            false,
            &["view group", "view content", "create content"],
        ),
        role("manager", RoleScope::Individual, true, &[]),
    ];
    t
}

/// A fixture whose cleanup removes everything made under its marker and
/// proves nothing is left.
async fn fixture(app: &'static TestApp, tag: &str) -> Fixture {
    let sfx = Uuid::now_v7().simple().to_string();
    let sfx = &sfx[sfx.len() - 10..];
    let f = Fixture {
        app,
        group_type: format!("b298c{tag}g{sfx}"),
        doc: format!("b298c{tag}d{sfx}"),
        marker: format!("b298c{tag}{sfx}"),
        users: Arc::new(Mutex::new(Vec::new())),
    };
    app.state
        .content_types()
        .create(&f.doc, "B298c doc", None, serde_json::json!({"fields": []}))
        .await
        .expect("doc type");
    let (db, marker, gt, doc, users) = (
        app.db.clone(),
        f.marker.clone(),
        f.group_type.clone(),
        f.doc.clone(),
        f.users.clone(),
    );
    defer_cleanup(move || async move {
        let ids: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM item WHERE title LIKE $1")
            .bind(format!("%{marker}%"))
            .fetch_all(&db)
            .await
            .unwrap_or_default();
        let _ = app.state.groups().delete_type(&gt).await;
        sqlx::query("DELETE FROM item WHERE id = ANY($1)")
            .bind(&ids)
            .execute(&db)
            .await
            .ok();
        sqlx::query("DELETE FROM mail_outbox WHERE recipient LIKE $1")
            .bind(format!("%{marker}%"))
            .execute(&db)
            .await
            .ok();
        for t in [&gt, &doc] {
            let _ = ItemType::delete(&db, t).await;
        }
        let users: Vec<Uuid> = users.lock().unwrap().clone();
        sqlx::query("DELETE FROM users WHERE id = ANY($1)")
            .bind(&users)
            .execute(&db)
            .await
            .ok();
        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM item WHERE title LIKE $1) \
             + (SELECT COUNT(*) FROM group_type WHERE machine_name = $2) \
             + (SELECT COUNT(*) FROM item_type WHERE type = $2 OR type = $3) \
             + (SELECT COUNT(*) FROM group_relationship WHERE target_id = ANY($4)) \
             + (SELECT COUNT(*) FROM mail_outbox WHERE recipient LIKE $1) \
             + (SELECT COUNT(*) FROM users WHERE id = ANY($4))",
        )
        .bind(format!("%{marker}%"))
        .bind(&gt)
        .bind(&doc)
        .bind(&users)
        .fetch_one(&db)
        .await
        .unwrap_or(-1);
        assert_eq!(left, 0, "the test left rows behind");
    });
    f
}

impl Fixture {
    /// A user named under the marker, so their mail is found and removed.
    async fn user(&self, who: &str) -> (UserContext, String) {
        let name = format!("{who}{}", self.marker);
        let mail = format!("{name}@{}.example.com", self.marker);
        self.app
            .create_test_user(&name, "test-password-123", &mail)
            .await;
        let id = common::user_id_of(self.app, &name).await;
        self.users.lock().unwrap().push(id);
        (
            UserContext::authenticated(id, vec!["publish content".to_string()])
                .with_roles(vec![AUTH.to_string()]),
            mail,
        )
    }

    /// A group created by `manager`, who becomes its first member and manager.
    async fn group(&self, manager: &UserContext) -> Uuid {
        self.app
            .state
            .groups()
            .create_group(
                &self.group_type,
                &format!("{} group", self.marker),
                1,
                manager,
            )
            .await
            .expect("group")
            .id
    }

    async fn count(&self, group: Uuid) -> i32 {
        self.app
            .state
            .groups()
            .stats(group)
            .await
            .unwrap()
            .unwrap()
            .member_count
    }

    async fn state(&self, group: Uuid, user: &UserContext) -> Option<MemberState> {
        self.app
            .state
            .groups()
            .membership(group, user.id)
            .await
            .unwrap()
    }

    async fn mails_to(&self, mail: &str) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM mail_outbox WHERE recipient = $1")
            .bind(mail)
            .fetch_one(&self.app.db)
            .await
            .unwrap()
    }
}

fn refusal(e: &anyhow::Error) -> GroupError {
    e.downcast_ref::<GroupError>()
        .unwrap_or_else(|| panic!("not a group refusal: {e:#}"))
        .clone()
}

async fn app_with_mail() -> (TestApp, SmtpSink) {
    let sink = SmtpSink::start().await;
    let port = sink.port;
    let app = TestApp::with_config(move |config| {
        config.smtp_host = Some("127.0.0.1".to_string());
        config.smtp_port = port;
        config.smtp_encryption = "none".to_string();
    })
    .await;
    (app, sink)
}

#[test]
fn open_policy_joins_and_leaves_and_counts_follow() {
    run_test(async {
        let app = common::shared_app().await;
        let f = fixture(app, "open").await;
        let groups = app.state.groups();
        groups
            .save_type(&group_type(&f, JoinPolicy::Open, None))
            .await
            .unwrap();
        let (manager, _) = f.user("mgr").await;
        let (joiner, _) = f.user("joiner").await;
        let g = f.group(&manager).await;
        assert_eq!(f.count(g).await, 1);

        groups.join(g, &joiner).await.unwrap();
        assert_eq!(f.state(g, &joiner).await, Some(MemberState::Active));
        assert_eq!(f.count(g).await, 2);
        let again = groups.join(g, &joiner).await.unwrap_err();
        assert_eq!(refusal(&again), GroupError::AlreadyMember);

        groups.leave(g, &joiner).await.unwrap();
        assert_eq!(f.state(g, &joiner).await, None);
        assert_eq!(f.count(g).await, 1);
        let gone = groups.leave(g, &joiner).await.unwrap_err();
        assert!(matches!(refusal(&gone), GroupError::NotMember(_)));

        // Anonymous visitors cannot join.
        let anon = UserContext::anonymous();
        assert!(groups.join(g, &anon).await.is_err());
    });
}

#[test]
fn request_policy_approves_and_rejects_and_mails_through_the_queue() {
    run_test(async {
        let (app, _sink) = app_with_mail().await;
        let app: &'static TestApp = Box::leak(Box::new(app));
        let f = fixture(app, "req").await;
        let groups = app.state.groups();
        groups
            .save_type(&group_type(&f, JoinPolicy::Request, None))
            .await
            .unwrap();
        let (manager, manager_mail) = f.user("mgr").await;
        let (asker, asker_mail) = f.user("asker").await;
        let (refused, refused_mail) = f.user("refused").await;
        let g = f.group(&manager).await;

        // Open joining is not available under the request policy.
        let e = groups.join(g, &asker).await.unwrap_err();
        assert!(matches!(refusal(&e), GroupError::JoinPolicy { .. }));

        groups.request(g, &asker).await.unwrap();
        groups.request(g, &refused).await.unwrap();
        assert_eq!(f.state(g, &asker).await, Some(MemberState::Pending));
        // A pending member is not counted.
        assert_eq!(f.count(g).await, 1);
        // The group's administrator was mailed once per request.
        assert_eq!(f.mails_to(&manager_mail).await, 2);
        let twice = groups.request(g, &asker).await.unwrap_err();
        assert_eq!(refusal(&twice), GroupError::AlreadyPending);

        // Only an administrator answers.
        let e = groups.approve(g, asker.id, &refused).await.unwrap_err();
        assert_eq!(refusal(&e), GroupError::NotAllowed);

        groups.approve(g, asker.id, &manager).await.unwrap();
        groups.reject(g, refused.id, &manager).await.unwrap();
        assert_eq!(f.state(g, &asker).await, Some(MemberState::Active));
        assert_eq!(f.state(g, &refused).await, None);
        assert_eq!(f.count(g).await, 2);
        assert_eq!(f.mails_to(&asker_mail).await, 1);
        assert_eq!(f.mails_to(&refused_mail).await, 1);
    });
}

#[test]
fn invite_policy_invites_by_name_and_email_and_the_invitee_answers() {
    run_test(async {
        let (app, _sink) = app_with_mail().await;
        let app: &'static TestApp = Box::leak(Box::new(app));
        let f = fixture(app, "inv").await;
        let groups = app.state.groups();
        groups
            .save_type(&group_type(&f, JoinPolicy::Invite, None))
            .await
            .unwrap();
        let (manager, _) = f.user("mgr").await;
        let (by_name, by_name_mail) = f.user("byname").await;
        let (by_mail, by_mail_mail) = f.user("bymail").await;
        let (stranger, _) = f.user("stranger").await;
        let g = f.group(&manager).await;
        let name_of = |mail: &str| mail.split('@').next().unwrap().to_string();

        // No joining, no requesting, no inviting without the permission.
        assert!(groups.join(g, &stranger).await.is_err());
        let e = groups.invite(g, by_name.id, &stranger).await.unwrap_err();
        assert_eq!(refusal(&e), GroupError::NotAllowed);

        groups
            .invite_by_name_or_email(g, &name_of(&by_name_mail), &manager)
            .await
            .unwrap();
        groups
            .invite_by_name_or_email(g, &by_mail_mail.to_uppercase(), &manager)
            .await
            .unwrap();
        let e = groups
            .invite_by_name_or_email(g, "nobody-has-this-name", &manager)
            .await
            .unwrap_err();
        assert!(matches!(refusal(&e), GroupError::UnknownUserName(_)));
        assert_eq!(f.state(g, &by_name).await, Some(MemberState::Invited));
        assert_eq!(f.count(g).await, 1, "an invitation is not a member");
        assert_eq!(f.mails_to(&by_name_mail).await, 1);

        // An invited user is still an outsider until they accept.
        groups.accept(g, &by_name).await.unwrap();
        groups.decline(g, &by_mail).await.unwrap();
        assert_eq!(f.state(g, &by_name).await, Some(MemberState::Active));
        assert_eq!(f.state(g, &by_mail).await, None);
        assert_eq!(f.count(g).await, 2);
        let e = groups.accept(g, &by_mail).await.unwrap_err();
        assert_eq!(refusal(&e), GroupError::NotInvited);
        let (members, total) = groups.members(g, None, 50, 0).await.unwrap();
        assert_eq!((members.len(), total), (2, 2));
    });
}

#[test]
fn closed_policy_only_an_administrator_adds() {
    run_test(async {
        let app = common::shared_app().await;
        let f = fixture(app, "closed").await;
        let groups = app.state.groups();
        groups
            .save_type(&group_type(&f, JoinPolicy::Closed, None))
            .await
            .unwrap();
        let (manager, _) = f.user("mgr").await;
        let (added, _) = f.user("added").await;
        let (other, _) = f.user("other").await;
        let g = f.group(&manager).await;

        assert!(groups.join(g, &other).await.is_err());
        assert!(groups.request(g, &other).await.is_err());
        assert!(groups.invite(g, other.id, &manager).await.is_err());
        let e = groups.add_as(g, added.id, &[], &other).await.unwrap_err();
        assert_eq!(refusal(&e), GroupError::NotAllowed);

        groups
            .add_as(g, added.id, &["manager".to_string()], &manager)
            .await
            .unwrap();
        assert_eq!(f.state(g, &added).await, Some(MemberState::Active));
        assert_eq!(
            groups.individual_roles(g, added.id).await.unwrap(),
            vec!["manager".to_string()]
        );
        // The new manager can now add someone.
        groups.add_as(g, other.id, &[], &added).await.unwrap();
        assert_eq!(f.count(g).await, 3);
        assert!(groups.remove_as(g, other.id, &added).await.unwrap());
        assert_eq!(f.count(g).await, 2);
    });
}

#[test]
fn an_invitation_expires_and_the_sweep_removes_it() {
    run_test(async {
        let app = common::shared_app().await;
        let _turn = common::sweep_turn(&app.db).await;
        let f = fixture(app, "exp").await;
        let groups = app.state.groups();
        let mut t = group_type(&f, JoinPolicy::Invite, None);
        t.invite_expiry_days = 3;
        groups.save_type(&t).await.unwrap();
        let (manager, _) = f.user("mgr").await;
        let (late, _) = f.user("late").await;
        let (swept, _) = f.user("swept").await;
        let g = f.group(&manager).await;

        groups.invite(g, late.id, &manager).await.unwrap();
        groups.invite(g, swept.id, &manager).await.unwrap();
        let expires: i64 = sqlx::query_scalar(
            "SELECT (data->>'expires')::bigint FROM group_relationship \
             WHERE group_id = $1 AND target_id = $2",
        )
        .bind(g)
        .bind(late.id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        let now = chrono::Utc::now().timestamp();
        assert!((expires - (now + 3 * 86_400)).abs() < 60, "three days out");

        // Both lapse.
        sqlx::query(
            "UPDATE group_relationship SET data = jsonb_set(data, '{expires}', to_jsonb($2::bigint)) \
             WHERE group_id = $1 AND state = 'invited'",
        )
        .bind(g)
        .bind(now - 10)
        .execute(&app.db)
        .await
        .unwrap();
        // A lapsed invitation is not listed, and cannot be accepted.
        let (listed, _) = groups
            .members(g, Some(MemberState::Invited), 50, 0)
            .await
            .unwrap();
        assert!(listed.is_empty());
        let e = groups.accept(g, &late).await.unwrap_err();
        assert_eq!(refusal(&e), GroupError::InviteExpired);
        assert_eq!(f.state(g, &late).await, None, "the refusal removed it");
        assert_eq!(f.count(g).await, 1);

        assert_eq!(groups.expire_invitations_in(Some(g)).await.unwrap(), 1);
        assert_eq!(f.state(g, &swept).await, None);
    });
}

#[test]
fn many_approvals_of_one_request_have_one_winner() {
    run_test(async {
        let app = common::shared_app().await;
        let f = fixture(app, "race").await;
        let groups = app.state.groups();
        groups
            .save_type(&group_type(&f, JoinPolicy::Request, None))
            .await
            .unwrap();
        let (manager, _) = f.user("mgr").await;
        let (asker, _) = f.user("asker").await;
        let g = f.group(&manager).await;
        groups.request(g, &asker).await.unwrap();

        let mut tasks = Vec::new();
        for i in 0..8 {
            let (groups, manager, asker) = (groups.clone(), manager.clone(), asker.clone());
            tasks.push(tokio::spawn(async move {
                // Half approve, half reject: still one answer wins.
                if i % 2 == 0 {
                    groups.approve(g, asker.id, &manager).await
                } else {
                    groups.reject(g, asker.id, &manager).await
                }
            }));
        }
        let mut won = 0;
        for t in tasks {
            match t.await.unwrap() {
                Ok(()) => won += 1,
                Err(e) => assert_eq!(refusal(&e), GroupError::NotPending),
            }
        }
        assert_eq!(won, 1, "exactly one answer wins");
        let state = f.state(g, &asker).await;
        let expected = if state.is_some() { 2 } else { 1 };
        assert_eq!(f.count(g).await, expected, "the count follows the winner");
    });
}

#[test]
fn an_accept_against_decline_and_accept_has_one_winner() {
    run_test(async {
        let app = common::shared_app().await;
        let f = fixture(app, "answer").await;
        let groups = app.state.groups();
        groups
            .save_type(&group_type(&f, JoinPolicy::Invite, None))
            .await
            .unwrap();
        let (manager, _) = f.user("mgr").await;
        let (invitee, _) = f.user("invitee").await;
        let g = f.group(&manager).await;
        groups.invite(g, invitee.id, &manager).await.unwrap();

        let mut tasks = Vec::new();
        for i in 0..6 {
            let (groups, invitee) = (groups.clone(), invitee.clone());
            tasks.push(tokio::spawn(async move {
                if i % 3 == 0 {
                    groups.decline(g, &invitee).await
                } else {
                    groups.accept(g, &invitee).await
                }
            }));
        }
        let mut won = 0;
        for t in tasks {
            match t.await.unwrap() {
                Ok(()) => won += 1,
                Err(e) => assert_eq!(refusal(&e), GroupError::NotInvited),
            }
        }
        assert_eq!(won, 1);
        let expected = if f.state(g, &invitee).await.is_some() {
            2
        } else {
            1
        };
        assert_eq!(f.count(g).await, expected);
    });
}

#[test]
fn max_members_holds_on_every_path_and_under_a_race() {
    run_test(async {
        let app = common::shared_app().await;
        let f = fixture(app, "max").await;
        let groups = app.state.groups();
        // The manager is member 1 of 3.
        groups
            .save_type(&group_type(&f, JoinPolicy::Open, Some(3)))
            .await
            .unwrap();
        let (manager, _) = f.user("mgr").await;
        let g = f.group(&manager).await;

        // Eight people race for the two free places.
        let mut racers = Vec::new();
        for i in 0..8 {
            let (u, _) = f.user(&format!("racer{i}")).await;
            racers.push(u);
        }
        let mut tasks = Vec::new();
        for u in racers.clone() {
            let groups = groups.clone();
            tasks.push(tokio::spawn(async move { groups.join(g, &u).await }));
        }
        let mut joined = 0;
        for t in tasks {
            match t.await.unwrap() {
                Ok(()) => joined += 1,
                Err(e) => assert!(matches!(refusal(&e), GroupError::MemberLimit(3))),
            }
        }
        assert_eq!(joined, 2);
        assert_eq!(f.count(g).await, 3);

        // The other paths refuse the full group the same way.
        let (late, _) = f.user("late").await;
        let e = groups.add_as(g, late.id, &[], &manager).await.unwrap_err();
        assert!(matches!(refusal(&e), GroupError::MemberLimit(3)));

        // A pending request cannot be approved, an invitation cannot be
        // accepted, while the group is full; both can once there is room.
        let mut t = group_type(&f, JoinPolicy::Request, Some(3));
        groups.save_type(&t).await.unwrap();
        groups.request(g, &late).await.unwrap();
        let e = groups.approve(g, late.id, &manager).await.unwrap_err();
        assert!(matches!(refusal(&e), GroupError::MemberLimit(3)));
        assert_eq!(f.state(g, &late).await, Some(MemberState::Pending));

        for u in &racers {
            if groups.leave(g, u).await.is_ok() {
                break;
            }
        }
        groups.approve(g, late.id, &manager).await.unwrap();
        assert_eq!(f.count(g).await, 3);

        t.join_policy = JoinPolicy::Invite;
        groups.save_type(&t).await.unwrap();
        let (guest, _) = f.user("guest").await;
        groups.invite(g, guest.id, &manager).await.unwrap();
        let e = groups.accept(g, &guest).await.unwrap_err();
        assert!(matches!(refusal(&e), GroupError::MemberLimit(3)));
        assert_eq!(f.state(g, &guest).await, Some(MemberState::Invited));
    });
}

#[test]
fn content_is_created_with_its_relationship_in_one_transaction() {
    run_test(async {
        let app = common::shared_app().await;
        let f = fixture(app, "content").await;
        let groups = app.state.groups();
        groups
            .save_type(&group_type(&f, JoinPolicy::Open, None))
            .await
            .unwrap();
        let (manager, _) = f.user("mgr").await;
        let (member, _) = f.user("member").await;
        let (outsider, _) = f.user("outsider").await;
        let g = f.group(&manager).await;
        groups.join(g, &member).await.unwrap();

        let item = groups
            .create_content_as(
                g,
                &f.doc,
                &format!("{} note", f.marker),
                serde_json::json!({}),
                1,
                &member,
            )
            .await
            .unwrap();
        assert_eq!(groups.groups_of_item(item.id).await.unwrap(), vec![g]);
        assert_eq!(groups.stats(g).await.unwrap().unwrap().content_count, 1);

        // A save that fails leaves no relationship and no count.
        let before = groups.stats(g).await.unwrap().unwrap().content_count;
        let nonexistent_type = format!("{}nope", f.doc);
        assert!(
            groups
                .create_content_as(
                    g,
                    &nonexistent_type,
                    &format!("{} bad", f.marker),
                    serde_json::json!({}),
                    1,
                    &member
                )
                .await
                .is_err()
        );
        assert_eq!(
            groups.stats(g).await.unwrap().unwrap().content_count,
            before
        );
        // An item the group's type lists, but whose save is refused partway:
        // a title past the column's width fails inside the transaction.
        let too_long = "x".repeat(70_000);
        let failed = groups
            .create_content_as(g, &f.doc, &too_long, serde_json::json!({}), 1, &member)
            .await;
        assert!(failed.is_err());
        let orphans: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM group_relationship gc WHERE gc.group_id = $1 \
             AND gc.kind = 'content' AND NOT EXISTS (SELECT 1 FROM item WHERE id = gc.target_id)",
        )
        .bind(g)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(orphans, 0);
        assert_eq!(
            groups.stats(g).await.unwrap().unwrap().content_count,
            before
        );

        // An outsider may not create content there.
        let e = groups
            .create_content_as(
                g,
                &f.doc,
                &format!("{} no", f.marker),
                serde_json::json!({}),
                1,
                &outsider,
            )
            .await
            .unwrap_err();
        assert_eq!(refusal(&e), GroupError::NotAllowed);
    });
}

#[test]
fn host_calls_act_as_the_user() {
    run_test(async {
        let app = common::shared_app().await;
        let f = fixture(app, "host").await;
        let groups = app.state.groups();
        groups
            .save_type(&group_type(&f, JoinPolicy::Request, None))
            .await
            .unwrap();
        let (manager, _) = f.user("mgr").await;
        let (asker, _) = f.user("asker").await;
        let g = f.group(&manager).await;
        let gid = g.to_string();
        let services = app.state.tap_services();

        assert!(
            host_group::is_member(services, &manager, &gid)
                .await
                .unwrap()
        );
        assert!(!host_group::is_member(services, &asker, &gid).await.unwrap());
        assert_eq!(
            host_group::member_roles(services, &manager, &gid)
                .await
                .unwrap(),
            r#"["manager"]"#
        );
        assert!(
            host_group::has_permission(services, &manager, &gid, "administer members")
                .await
                .unwrap()
        );
        assert!(
            !host_group::has_permission(services, &asker, &gid, "administer members")
                .await
                .unwrap()
        );
        assert_eq!(
            host_group::is_member(services, &asker, "not-a-uuid")
                .await
                .unwrap_err(),
            trovato_sdk::host_errors::ERR_GROUP_INVALID
        );

        // The request is the user's own; the policy decides what it means.
        let ask = serde_json::json!({"kind": "member", "target_id": asker.id}).to_string();
        let out = host_group::add_relationship(services, &asker, &gid, &ask)
            .await
            .unwrap();
        assert!(out.contains("request"));
        // Only the administrator approves; the asker cannot approve themself.
        let approve = serde_json::json!({"kind": "member", "target_id": asker.id, "op": "approve"})
            .to_string();
        assert_eq!(
            host_group::add_relationship(services, &asker, &gid, &approve)
                .await
                .unwrap_err(),
            trovato_sdk::host_errors::ERR_GROUP_CONFLICT
        );
        host_group::add_relationship(services, &manager, &gid, &approve)
            .await
            .unwrap();
        assert!(host_group::is_member(services, &asker, &gid).await.unwrap());

        // Lists are paged, and a member sees the active ones.
        let mine = host_group::my_groups(services, &asker, 0, 10)
            .await
            .unwrap();
        let mine: serde_json::Value = serde_json::from_str(&mine).unwrap();
        assert_eq!(mine["total"], 1);
        let members = host_group::group_members(services, &asker, &gid, 0, 1)
            .await
            .unwrap();
        let members: serde_json::Value = serde_json::from_str(&members).unwrap();
        assert_eq!(members["total"], 2);
        assert_eq!(members["members"].as_array().unwrap().len(), 1);

        // Leaving is removing one's own relationship.
        assert!(
            host_group::remove_relationship(services, &asker, &gid, &ask)
                .await
                .unwrap()
        );
        assert!(!host_group::is_member(services, &asker, &gid).await.unwrap());
        assert!(
            !host_group::remove_relationship(services, &asker, &gid, &ask)
                .await
                .unwrap()
        );
    });
}

#[test]
fn a_plugin_asks_whether_an_items_groups_let_the_user_act_on_it() {
    run_test(async {
        let app = common::shared_app().await;
        let f = fixture(app, "allows").await;
        let groups = app.state.groups();
        // Outsiders see the group and nothing in it, and its rules govern
        // viewing alone.
        let mut t = group_type(&f, JoinPolicy::Open, None);
        t.governs = vec!["view".to_string()];
        t.roles[0] = role("visitor", RoleScope::Outsider, false, &["view group"]);
        groups.save_type(&t).await.unwrap();
        let (manager, _) = f.user("mgr").await;
        let (member, _) = f.user("member").await;
        let (outsider, _) = f.user("outsider").await;
        let g = f.group(&manager).await;
        groups.join(g, &member).await.unwrap();
        let doc = groups
            .create_content_as(
                g,
                &f.doc,
                &format!("{} note", f.marker),
                serde_json::json!({}),
                1,
                &member,
            )
            .await
            .unwrap()
            .id
            .to_string();
        let services = app.state.tap_services();
        let asks = async |user: &UserContext, item: &str, op: &str| {
            host_group::allows(services, user, item, op).await
        };

        assert_eq!(asks(&member, &doc, "view").await, Ok(true));
        assert_eq!(asks(&outsider, &doc, "view").await, Ok(false));
        assert_eq!(asks(&outsider, &g.to_string(), "view").await, Ok(true));
        // The rules do not govern an update: they do not stop it.
        assert_eq!(asks(&outsider, &doc, "edit").await, Ok(true));
        // They do once the type governs it.
        t.governs.push("update".to_string());
        groups.save_type(&t).await.unwrap();
        assert_eq!(asks(&outsider, &doc, "update").await, Ok(false));
        assert_eq!(asks(&manager, &doc, "update").await, Ok(true));

        // An item that is not there is one nobody may touch.
        let gone = Uuid::now_v7().to_string();
        assert_eq!(asks(&member, &gone, "view").await, Ok(false));
        assert_eq!(
            asks(&member, &doc, "publish").await,
            Err(trovato_sdk::host_errors::ERR_GROUP_INVALID)
        );
    });
}

#[test]
fn an_unpublished_group_is_hidden_from_a_viewer_who_may_only_view_published_ones() {
    run_test(async {
        let app = common::shared_app().await;
        let f = fixture(app, "unpub").await;
        let groups = app.state.groups();
        groups
            .save_type(&group_type(&f, JoinPolicy::Open, None))
            .await
            .unwrap();
        let (manager, _) = f.user("mgr").await;
        let (stranger, _) = f.user("stranger").await;
        let g = groups
            .create_group(&f.group_type, &format!("{} draft", f.marker), 0, &manager)
            .await
            .unwrap()
            .id;
        let gid = g.to_string();
        let services = app.state.tap_services();

        assert!(
            host_group::group_info(services, &manager, &gid)
                .await
                .is_ok()
        );
        for denied in [
            host_group::group_info(services, &stranger, &gid)
                .await
                .unwrap_err(),
            host_group::group_members(services, &stranger, &gid, 0, 10)
                .await
                .unwrap_err(),
        ] {
            assert_eq!(denied, trovato_sdk::host_errors::ERR_GROUP_DENIED);
        }
        // Published, the same viewer sees it.
        sqlx::query("UPDATE item SET status = 1 WHERE id = $1")
            .bind(g)
            .execute(&app.db)
            .await
            .unwrap();
        assert!(
            host_group::group_info(services, &stranger, &gid)
                .await
                .is_ok()
        );
    });
}

#[test]
fn a_stale_answer_cannot_end_a_membership_that_changed() {
    run_test(async {
        let app = common::shared_app().await;
        let f = fixture(app, "stale").await;
        let groups = app.state.groups();
        groups
            .save_type(&group_type(&f, JoinPolicy::Invite, None))
            .await
            .unwrap();
        let (manager, _) = f.user("mgr").await;
        let (invitee, _) = f.user("invitee").await;
        let g = f.group(&manager).await;
        let gid = g.to_string();
        let services = app.state.tap_services();
        groups.invite(g, invitee.id, &manager).await.unwrap();

        // Accept first; the decline form still open in another tab is refused.
        let accept = serde_json::json!({"kind": "member", "target_id": invitee.id, "op": "accept"})
            .to_string();
        host_group::add_relationship(services, &invitee, &gid, &accept)
            .await
            .unwrap();
        let answer = |op: &str| {
            serde_json::json!({"kind": "member", "target_id": invitee.id, "op": op}).to_string()
        };
        for op in ["decline", "withdraw"] {
            assert!(
                host_group::remove_relationship(services, &invitee, &gid, &answer(op))
                    .await
                    .is_err(),
                "{op} must not end an active membership"
            );
        }
        assert_eq!(f.state(g, &invitee).await, Some(MemberState::Active));
        assert_eq!(f.count(g).await, 2);
        // A real leave still works.
        assert!(
            host_group::remove_relationship(services, &invitee, &gid, &answer("leave"))
                .await
                .unwrap()
        );
        assert_eq!(f.state(g, &invitee).await, None);
    });
}

#[test]
fn a_lapsed_invitation_is_gone_to_the_overview_and_a_request_replaces_it() {
    run_test(async {
        let app = common::shared_app().await;
        let f = fixture(app, "lapse").await;
        let groups = app.state.groups();
        groups
            .save_type(&group_type(&f, JoinPolicy::Invite, None))
            .await
            .unwrap();
        let (manager, _) = f.user("mgr").await;
        let (invitee, _) = f.user("invitee").await;
        let g = f.group(&manager).await;
        groups.invite(g, invitee.id, &manager).await.unwrap();
        sqlx::query(
            "UPDATE group_relationship SET data = '{\"expires\": 1}'::jsonb \
             WHERE group_id = $1 AND target_id = $2",
        )
        .bind(g)
        .bind(invitee.id)
        .execute(&app.db)
        .await
        .unwrap();
        let info = host_group::group_info(app.state.tap_services(), &invitee, &g.to_string())
            .await
            .unwrap();
        assert!(info.contains("\"membership\":\"none\""), "{info}");

        groups
            .save_type(&group_type(&f, JoinPolicy::Request, None))
            .await
            .unwrap();
        groups.request(g, &invitee).await.unwrap();
        assert_eq!(f.state(g, &invitee).await, Some(MemberState::Pending));
    });
}

#[test]
fn an_unauthorized_invite_cannot_tell_a_known_address_from_an_unknown_one() {
    run_test(async {
        let app = common::shared_app().await;
        let f = fixture(app, "probe").await;
        let groups = app.state.groups();
        groups
            .save_type(&group_type(&f, JoinPolicy::Invite, None))
            .await
            .unwrap();
        let (manager, _) = f.user("mgr").await;
        let (stranger, _) = f.user("stranger").await;
        let (_, known_mail) = f.user("known").await;
        let g = f.group(&manager).await;
        for probe in [known_mail.as_str(), "nobody-at-all@example.com"] {
            let e = groups
                .invite_by_name_or_email(g, probe, &stranger)
                .await
                .unwrap_err();
            assert_eq!(refusal(&e), GroupError::NotAllowed, "{probe}");
        }
    });
}

#[test]
fn an_administrator_adds_a_member_by_name_and_a_background_caller_may_not() {
    run_test(async {
        let app = common::shared_app().await;
        let f = fixture(app, "addn").await;
        let groups = app.state.groups();
        groups
            .save_type(&group_type(&f, JoinPolicy::Closed, None))
            .await
            .unwrap();
        let (manager, _) = f.user("mgr").await;
        let (newcomer, mail) = f.user("newcomer").await;
        let g = f.group(&manager).await;
        let gid = g.to_string();
        let services = app.state.tap_services();
        let add =
            serde_json::json!({"kind": "member", "op": "add", "name_or_email": mail}).to_string();
        assert_eq!(
            host_group::add_relationship(services, &newcomer, &gid, &add)
                .await
                .unwrap_err(),
            trovato_sdk::host_errors::ERR_GROUP_DENIED
        );
        assert_eq!(
            host_group::add_relationship(services, &UserContext::system_unloaded(), &gid, &add)
                .await
                .unwrap_err(),
            trovato_sdk::host_errors::ERR_GROUP_DENIED
        );
        host_group::add_relationship(services, &manager, &gid, &add)
            .await
            .unwrap();
        assert_eq!(f.state(g, &newcomer).await, Some(MemberState::Active));
    });
}

// ---------------------------------------------------------------------------
// B599: lapsed invitations are swept by the scheduled cron run.
// ---------------------------------------------------------------------------

/// The `delete` events this binary's service has emitted: the group, the
/// action and the tenant scope each ran in. Only those are kept.
static EVENTS: Mutex<Vec<(Uuid, String)>> = Mutex::new(Vec::new());

fn watch_events(app: &'static TestApp) {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        app.state.groups().set_event_probe(Arc::new(|json, _| {
            let Ok(e) = serde_json::from_str::<serde_json::Value>(json) else {
                return;
            };
            if e["event"] != "delete" {
                return;
            }
            let group = e["group_id"].as_str().and_then(|g| g.parse::<Uuid>().ok());
            if let Some(group) = group {
                let action = e["action"].as_str().unwrap_or_default().to_string();
                EVENTS.lock().unwrap().push((group, action));
            }
        }));
    });
}

/// The actions of the `delete` events emitted for `group`.
fn deletes_of(group: Uuid) -> Vec<String> {
    EVENTS
        .lock()
        .unwrap()
        .iter()
        .filter(|(g, _)| *g == group)
        .map(|(_, action)| action.clone())
        .collect()
}

/// One complete cron run. The cron lock is site wide and other suites run
/// cron too: a skipped cycle is another holder, so try again.
async fn cron_run() {
    use trovato_kernel::cron::CronResult;
    for _ in 0..240 {
        match Box::pin(common::shared_app().await.state.cron().run()).await {
            CronResult::Skipped => tokio::time::sleep(std::time::Duration::from_millis(250)).await,
            CronResult::Completed { .. } => return,
            CronResult::Failed(e) => panic!("the cron run failed: {e}"),
        }
    }
    panic!("the cron lock was never free");
}

async fn invitations_of(f: &Fixture, group: Uuid) -> i64 {
    sqlx::query_scalar(
        "SELECT COUNT(*) FROM group_relationship WHERE group_id = $1 AND state = 'invited'",
    )
    .bind(group)
    .fetch_one(&f.app.db)
    .await
    .unwrap()
}

/// Set every invitation of `group` to expire at `at`.
async fn expire_at(f: &Fixture, group: Uuid, at: i64) {
    sqlx::query(
        "UPDATE group_relationship SET data = jsonb_set(data, '{expires}', to_jsonb($2::bigint)) \
         WHERE group_id = $1 AND state = 'invited'",
    )
    .bind(group)
    .bind(at)
    .execute(&f.app.db)
    .await
    .unwrap();
}

#[test]
fn cron_deletes_a_lapsed_invitation_and_keeps_an_open_one() {
    run_test(async {
        let app = common::shared_app().await;
        let _turn = common::sweep_turn(&app.db).await;
        watch_events(app);
        let f = fixture(app, "cronexp").await;
        let groups = app.state.groups();
        groups
            .save_type(&group_type(&f, JoinPolicy::Invite, None))
            .await
            .unwrap();
        let (manager, _) = f.user("mgr").await;
        let (lapsed, _) = f.user("lapsed").await;
        let (open, _) = f.user("open").await;
        let g = f.group(&manager).await;
        groups.invite(g, lapsed.id, &manager).await.unwrap();
        // Lapse the first only; the second keeps its 14 days.
        sqlx::query(
            "UPDATE group_relationship SET data = jsonb_set(data, '{expires}', to_jsonb($3::bigint)) \
             WHERE group_id = $1 AND target_id = $2",
        )
        .bind(g)
        .bind(lapsed.id)
        .bind(chrono::Utc::now().timestamp() - 10)
        .execute(&app.db)
        .await
        .unwrap();
        groups.invite(g, open.id, &manager).await.unwrap();
        assert_eq!(invitations_of(&f, g).await, 2);

        cron_run().await;

        assert_eq!(f.state(g, &lapsed).await, None, "the lapsed one is gone");
        assert_eq!(
            f.state(g, &open).await,
            Some(MemberState::Invited),
            "an open one survives"
        );
        assert_eq!(deletes_of(g), vec!["expire".to_string()]);
    });
}

#[test]
fn a_backlog_of_lapsed_invitations_clears_within_three_cron_runs() {
    run_test(async {
        let app = common::shared_app().await;
        let _turn = common::sweep_turn(&app.db).await;
        watch_events(app);
        let f = fixture(app, "backlog").await;
        app.state
            .groups()
            .save_type(&group_type(&f, JoinPolicy::Invite, None))
            .await
            .unwrap();
        let (manager, _) = f.user("mgr").await;
        let g = f.group(&manager).await;
        sqlx::query(
            "INSERT INTO group_relationship \
             (id, group_id, kind, target_type, target_id, state, created, data, tenant_id) \
             SELECT gen_random_uuid(), $1, 'member', 'user', gen_random_uuid(), 'invited', $2, \
                    jsonb_build_object('expires', $3::bigint), g.tenant_id \
             FROM item g, generate_series(1, 1200) WHERE g.id = $1",
        )
        .bind(g)
        .bind(chrono::Utc::now().timestamp() - 100)
        .bind(chrono::Utc::now().timestamp() - 10)
        .execute(&app.db)
        .await
        .unwrap();
        assert_eq!(invitations_of(&f, g).await, 1200);

        let mut runs = 0;
        while invitations_of(&f, g).await > 0 && runs < 3 {
            cron_run().await;
            runs += 1;
        }
        assert_eq!(invitations_of(&f, g).await, 0, "left after {runs} runs");
        assert_eq!(
            deletes_of(g).iter().filter(|a| *a == "expire").count(),
            1200,
            "one expire event each"
        );
    });
}

#[test]
fn a_lapsed_invitation_by_email_leaves_no_address_and_no_account_is_removed() {
    run_test(async {
        let app = common::shared_app().await;
        let _turn = common::sweep_turn(&app.db).await;
        let f = fixture(app, "mailexp").await;
        let groups = app.state.groups();
        groups
            .save_type(&group_type(&f, JoinPolicy::Invite, None))
            .await
            .unwrap();
        let (manager, _) = f.user("mgr").await;
        let (guest, guest_mail) = f.user("guest").await;
        let g = f.group(&manager).await;
        let accounts = || async {
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM users WHERE mail ILIKE $1")
                .bind(format!("%{}%", f.marker))
                .fetch_one(&app.db)
                .await
                .unwrap()
        };
        let before = accounts().await;

        // Invited by the address, which only looks the account up.
        groups
            .invite_by_name_or_email(g, &guest_mail, &manager)
            .await
            .unwrap();
        let stored: String = sqlx::query_scalar(
            "SELECT r::text FROM group_relationship r WHERE group_id = $1 AND state = 'invited'",
        )
        .bind(g)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert!(!stored.contains(&guest_mail), "the address is not stored");
        assert_eq!(accounts().await, before, "no placeholder account");

        expire_at(&f, g, chrono::Utc::now().timestamp() - 10).await;
        cron_run().await;

        assert_eq!(invitations_of(&f, g).await, 0);
        let anywhere: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM group_relationship WHERE data::text ILIKE $1")
                .bind(format!("%{}%", f.marker))
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(anywhere, 0, "no stored address");
        assert_eq!(accounts().await, before, "the invited account is kept");
        assert_eq!(
            common::user_id_of(app, &format!("guest{}", f.marker)).await,
            guest.id
        );
    });
}

#[test]
fn accept_decline_and_reinvite_are_unchanged_on_a_single_site() {
    run_test(async {
        let app = common::shared_app().await;
        let f = fixture(app, "single").await;
        let groups = app.state.groups();
        groups
            .save_type(&group_type(&f, JoinPolicy::Invite, None))
            .await
            .unwrap();
        let (manager, _) = f.user("mgr").await;
        let (a, _) = f.user("acc").await;
        let (d, _) = f.user("dec").await;
        let g = f.group(&manager).await;

        groups.invite(g, a.id, &manager).await.unwrap();
        groups.invite(g, d.id, &manager).await.unwrap();
        groups.accept(g, &a).await.unwrap();
        assert_eq!(f.state(g, &a).await, Some(MemberState::Active));
        groups.decline(g, &d).await.unwrap();
        assert_eq!(f.state(g, &d).await, None);

        // Re inviting a lapsed invitation renews it.
        groups.invite(g, d.id, &manager).await.unwrap();
        expire_at(&f, g, chrono::Utc::now().timestamp() - 10).await;
        groups.invite(g, d.id, &manager).await.unwrap();
        let expires: i64 = sqlx::query_scalar(
            "SELECT (data->>'expires')::bigint FROM group_relationship \
             WHERE group_id = $1 AND target_id = $2",
        )
        .bind(g)
        .bind(d.id)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert!(expires > chrono::Utc::now().timestamp());
        groups.accept(g, &d).await.unwrap();
        assert_eq!(f.count(g).await, 3);
    });
}
