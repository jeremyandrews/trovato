#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Seeds a database for the B298 screenshots and the browser run
//! (`tests/admin-a11y/b298-screenshots.mjs`): three group types, twelve
//! groups (one private type), sixteen people, members in every scope and
//! state, and real content.
//!
//! It is a tool, not a check, so it is ignored unless asked for, and it
//! leaves what it makes in place (that is its purpose). Run it by hand
//! against a scratch database:
//!
//! ```text
//! DATABASE_URL=postgres://.../trovato_screens \
//!   cargo test -p trovato-kernel --test group_screenshot_seed -- --ignored
//! ```
//!
//! then `trovato plugin enable trovato_groups` and `trovato serve` against it.

mod common;

use common::run_test;
use trovato_kernel::group::{
    GroupContentType, GroupRole, GroupType, GroupVisibility, JoinPolicy, RoleScope,
};
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const AUTH: &str = "authenticated user";
const ANON: &str = "anonymous user";
const PASSWORD: &str = "ScreenshotPass123!";

fn role(name: &str, label: &str, scope: RoleScope, admin: bool, perms: &[&str]) -> GroupRole {
    GroupRole {
        name: name.to_string(),
        label: label.to_string(),
        scope,
        site_roles: match scope {
            RoleScope::Individual => vec![],
            RoleScope::Outsider => vec![ANON.to_string(), AUTH.to_string()],
            RoleScope::Insider => vec![AUTH.to_string()],
        },
        admin,
        permissions: perms.iter().map(|s| s.to_string()).collect(),
    }
}

fn kind(name: &str, label: &str, vis: GroupVisibility, policy: JoinPolicy) -> GroupType {
    let mut t = GroupType::new(name, label, vis);
    t.join_policy = policy;
    t.creator_roles = vec!["manager".to_string()];
    t.content_types = vec![GroupContentType {
        item_type: "page".to_string(),
        cardinality: 1,
    }];
    t.roles = vec![
        role(
            "visitor",
            "Visitor",
            RoleScope::Outsider,
            false,
            &["view group", "view content"],
        ),
        role(
            "member",
            "Member",
            RoleScope::Insider,
            false,
            &["view group", "view content", "create content"],
        ),
        role(
            "moderator",
            "Moderator",
            RoleScope::Individual,
            false,
            &[
                "administer members",
                "update group",
                "view unpublished content",
            ],
        ),
        role("manager", "Manager", RoleScope::Individual, true, &[]),
    ];
    t
}

#[test]
#[ignore = "seeds a scratch database for the B298 screenshots; run by hand"]
fn seed_the_screenshot_site() {
    run_test(async {
        let app = common::shared_app().await;
        let groups = app.state.groups();
        let admin = UserContext::administrator(Uuid::nil(), vec![]);
        let _ = app
            .state
            .content_types()
            .create("page", "Page", None, serde_json::json!({"fields": []}))
            .await;

        let mut team = kind("team", "Team", GroupVisibility::Public, JoinPolicy::Open);
        team.max_members = Some(12);
        let club = kind("club", "Club", GroupVisibility::Public, JoinPolicy::Request);
        let board = kind(
            "board",
            "Board",
            GroupVisibility::Private,
            JoinPolicy::Invite,
        );
        for t in [&team, &club, &board] {
            groups.save_type(t).await.expect("type");
        }

        // The site administrator, and sixteen people.
        app.create_test_admin("seed_admin", PASSWORD, "seed_admin@example.com")
            .await;
        let names = [
            "alice", "bruno", "chen", "dana", "elif", "farid", "greta", "hiro", "ines", "jonas",
            "kaya", "luca", "mira", "nils", "orla", "pavel",
        ];
        let mut people = Vec::new();
        for n in names {
            app.create_test_user(n, PASSWORD, &format!("{n}@example.com"))
                .await;
            let id = common::user_id_of(app, n).await;
            people.push((
                n,
                UserContext::authenticated(id, vec!["publish content".to_string()])
                    .with_roles(vec![AUTH.to_string()]),
            ));
        }
        let person = |n: &str| &people.iter().find(|(m, _)| *m == n).unwrap().1;

        let specs: &[(&str, &str, &str)] = &[
            ("team", "Rust Reading Circle", "alice"),
            ("team", "Garden Volunteers", "bruno"),
            ("team", "Release Crew", "chen"),
            ("team", "Docs Sprint", "dana"),
            ("team", "Accessibility Audit", "elif"),
            ("club", "Chess Club", "farid"),
            ("club", "Film Society", "greta"),
            ("club", "Choir", "hiro"),
            ("club", "Trail Runners", "ines"),
            ("board", "Finance Board", "jonas"),
            ("board", "Hiring Board", "kaya"),
            ("board", "Ethics Board", "luca"),
        ];
        let mut made = Vec::new();
        for (ty, title, owner) in specs {
            let g = groups
                .create_group(ty, title, 1, person(owner))
                .await
                .expect("group");
            made.push((*ty, *title, g.id));
        }
        let id_of = |t: &str| made.iter().find(|(_, title, _)| *title == t).unwrap().2;

        // Members in every scope: active insiders, individual roles, and
        // outsiders who are only asked or invited.
        let reading = id_of("Rust Reading Circle");
        for n in ["bruno", "chen", "dana", "elif", "farid"] {
            groups.join(reading, person(n)).await.unwrap();
        }
        groups
            .set_roles_as(
                reading,
                person("bruno").id,
                &["moderator".to_string()],
                &admin,
            )
            .await
            .unwrap();
        let garden = id_of("Garden Volunteers");
        for n in ["alice", "greta", "hiro"] {
            groups.join(garden, person(n)).await.unwrap();
        }
        let docs = id_of("Docs Sprint");
        for n in [
            "alice", "bruno", "ines", "jonas", "kaya", "luca", "mira", "nils", "orla", "pavel",
            "farid",
        ] {
            groups.join(docs, person(n)).await.unwrap();
        }
        // Docs Sprint is at its limit of 12: the creator and eleven more.
        assert!(groups.join(docs, person("greta")).await.is_err());

        let chess = id_of("Chess Club");
        groups.request(chess, person("alice")).await.unwrap();
        groups.request(chess, person("dana")).await.unwrap();
        groups.request(chess, person("mira")).await.unwrap();
        groups
            .add_as(
                chess,
                person("bruno").id,
                &["moderator".to_string()],
                &admin,
            )
            .await
            .unwrap();
        groups
            .add_as(chess, person("chen").id, &[], &admin)
            .await
            .unwrap();
        let film = id_of("Film Society");
        groups
            .add_as(film, person("alice").id, &[], &admin)
            .await
            .unwrap();
        groups.request(film, person("nils")).await.unwrap();

        let finance = id_of("Finance Board");
        groups
            .invite(finance, person("alice").id, &admin)
            .await
            .unwrap();
        groups
            .invite(finance, person("dana").id, &admin)
            .await
            .unwrap();
        groups
            .add_as(
                finance,
                person("bruno").id,
                &["moderator".to_string()],
                &admin,
            )
            .await
            .unwrap();
        groups
            .add_as(finance, person("chen").id, &[], &admin)
            .await
            .unwrap();
        let hiring = id_of("Hiring Board");
        groups
            .add_as(hiring, person("alice").id, &[], &admin)
            .await
            .unwrap();

        // Real content.
        let notes: &[(&str, &str)] = &[
            ("Rust Reading Circle", "Notes: ownership and borrowing"),
            ("Rust Reading Circle", "Reading list for the autumn"),
            ("Rust Reading Circle", "Minutes of the March meeting"),
            ("Garden Volunteers", "Planting schedule for the allotment"),
            ("Docs Sprint", "Style guide for the tutorial"),
            ("Docs Sprint", "Open questions on the install page"),
            ("Chess Club", "Tournament rules for the spring ladder"),
            ("Finance Board", "Budget draft for next year"),
        ];
        for (group, title) in notes {
            let g = id_of(group);
            let author = person("alice");
            let item = app
                .state
                .items()
                .create(
                    CreateItem {
                        item_type: "page".to_string(),
                        title: (*title).to_string(),
                        author_id: author.id,
                        status: Some(1),
                        promote: Some(0),
                        sticky: Some(0),
                        fields: Some(serde_json::json!({})),
                        stage_id: Some(LIVE_STAGE_ID),
                        language: Some("en".to_string()),
                        log: None,
                    },
                    &admin,
                )
                .await
                .expect("page");
            groups.add_content(g, item.id).await.expect("content");
        }
        println!("seeded {} groups and {} people", made.len(), people.len());
    });
}
