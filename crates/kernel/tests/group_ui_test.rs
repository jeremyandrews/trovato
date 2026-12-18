#![allow(clippy::unwrap_used, clippy::expect_used)]
//! The `trovato_groups` pages, driven through the **real** wasm plugin and
//! the real router, as a browser without JavaScript would use them: load a
//! page, read the token out of the form, post it back.
//!
//! - join and leave under an `open` policy;
//! - ask to join and be approved under a `request` policy;
//! - an invitation answered from "My groups";
//! - a private group is a 404 to an outsider;
//! - a button posted without its token is refused;
//! - the directory, the members tab and the roles screen.
//!
//! `trovato_groups` is `default_enabled = false`, so this file installs it
//! and builds its own `TestApp`, as `book_tree_test` does. Requires Postgres,
//! Redis and `plugins/trovato_groups/trovato_groups.wasm`.

mod common;

use axum::body::Body;
use axum::http::{Request, StatusCode};
use common::{TestApp, defer_cleanup, run_test};
use trovato_kernel::group::{
    GroupContentType, GroupRole, GroupType, GroupVisibility, JoinPolicy, MemberState, RoleScope,
};
use trovato_kernel::models::ItemType;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const PLUGIN: &str = "trovato_groups";
const AUTH: &str = "authenticated user";

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// One turn at the `trovato_groups` status row, across every file that moves
/// it (`plugin_api_test`, `site_group_types_test`), held from reading the row until it
/// is put back: another process could otherwise read the row this one
/// installed as the state to restore and leave the plugin enabled for every
/// later target, or put the row back while this one's app is still loading
/// the plugins.
static GROUPS_TURN: common::SiteLock = common::SiteLock::new("plugin_trovato_groups");

/// The plugin's whole status row, every column, or `None` with no row.
async fn plugin_row(pool: &sqlx::PgPool) -> Option<serde_json::Value> {
    sqlx::query_scalar("SELECT to_jsonb(p) FROM plugin_status p WHERE name = $1")
        .bind(PLUGIN)
        .fetch_optional(pool)
        .await
        .expect("read the plugin status row")
}

/// Put the plugin's status row back as [`plugin_row`] found it: every column
/// of a row there was, or no row at all.
async fn restore_plugin_row(pool: &sqlx::PgPool, prior: Option<&serde_json::Value>) {
    match prior {
        Some(row) => {
            sqlx::query(
                "UPDATE plugin_status p SET (status, version, installed_at, updated_at, \
                 tap_install_called) = (r.status, r.version, r.installed_at, r.updated_at, \
                 r.tap_install_called) \
                 FROM jsonb_populate_record(NULL::plugin_status, $1) r WHERE p.name = $2",
            )
            .bind(row)
            .bind(PLUGIN)
            .execute(pool)
            .await
            .expect("restore the plugin status row");
        }
        None => {
            sqlx::query("DELETE FROM plugin_status WHERE name = $1")
                .bind(PLUGIN)
                .execute(pool)
                .await
                .expect("remove the plugin status row");
        }
    }
}

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app()))
            .join()
            .expect("groups fixture app init thread panicked")
    })
}

async fn build_app() -> TestApp {
    trovato_test_utils::env::load_dotenv();
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&database_url).await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .expect("connect for fixture setup");
    GROUPS_TURN
        .hold_while(async {
            let prior = plugin_row(&pool).await;
            trovato_kernel::plugin::status::install_plugin(&pool, PLUGIN, "0.106.0")
                .await
                .unwrap_or_else(|e| panic!("failed to install '{PLUGIN}': {e:#}"));
            // Built on its own task so that a panic while building still puts
            // the row back before it is raised again.
            let built = tokio::spawn(TestApp::with_config(move |config| {
                if std::env::var_os("PLUGINS_DIR").is_none() {
                    config.plugins_dirs = vec![common::project_root().join("plugins")];
                }
            }))
            .await;
            // The app has loaded the plugin (or failed to): the whole shared
            // row goes back as it was found, at once, or every other target
            // would start with the plugin enabled or another version.
            restore_plugin_row(&pool, prior.as_ref()).await;
            let app = built.unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()));
            pool.close().await;
            app
        })
        .await
}

async fn body_text(response: axum::response::Response) -> String {
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).to_string()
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

struct World {
    marker: String,
    group_type: String,
    users: std::sync::Arc<std::sync::Mutex<Vec<Uuid>>>,
}

async fn world(tag: &str, policy: JoinPolicy, visibility: GroupVisibility) -> World {
    let app = app();
    let sfx = Uuid::now_v7().simple().to_string();
    let sfx = &sfx[sfx.len() - 10..];
    let w = World {
        marker: format!("b298ui{tag}{sfx}"),
        group_type: format!("b298ui{tag}g{sfx}"),
        users: Default::default(),
    };
    let mut t = GroupType::new(&w.group_type, "UI team", visibility);
    t.join_policy = policy;
    t.creator_roles = vec!["manager".to_string()];
    t.content_types = vec![GroupContentType {
        item_type: "page".to_string(),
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
            &["view group", "view content"],
        ),
        role("manager", RoleScope::Individual, true, &[]),
    ];
    app.state.groups().save_type(&t).await.expect("type");
    let (db, marker, gt, users) = (
        app.db.clone(),
        w.marker.clone(),
        w.group_type.clone(),
        w.users.clone(),
    );
    defer_cleanup(move || async move {
        let _ = app.state.groups().delete_type(&gt).await;
        sqlx::query("DELETE FROM item WHERE title LIKE $1")
            .bind(format!("%{marker}%"))
            .execute(&db)
            .await
            .ok();
        let _ = ItemType::delete(&db, &gt).await;
        let users: Vec<Uuid> = users.lock().unwrap().clone();
        sqlx::query("DELETE FROM users WHERE id = ANY($1)")
            .bind(&users)
            .execute(&db)
            .await
            .ok();
        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM item WHERE title LIKE $1) \
             + (SELECT COUNT(*) FROM group_type WHERE machine_name = $2) \
             + (SELECT COUNT(*) FROM group_relationship WHERE target_id = ANY($3)) \
             + (SELECT COUNT(*) FROM users WHERE id = ANY($3))",
        )
        .bind(format!("%{marker}%"))
        .bind(&gt)
        .bind(&users)
        .fetch_one(&db)
        .await
        .unwrap_or(-1);
        assert_eq!(left, 0, "the test left rows behind");
    });
    w
}

impl World {
    async fn user(&self, who: &str) -> (UserContext, String, String) {
        let app = app();
        let name = format!("{who}{}", self.marker);
        app.create_test_user(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let id = common::user_id_of(app, &name).await;
        self.users.lock().unwrap().push(id);
        let cookies = app.login(&name, "test-password-123").await;
        (
            UserContext::authenticated(id, vec!["publish content".to_string()])
                .with_roles(vec![AUTH.to_string()]),
            cookies,
            name,
        )
    }

    async fn group(&self, manager: &UserContext) -> Uuid {
        app()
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
}

async fn get(cookies: &str, path: &str) -> (StatusCode, String) {
    let response = app()
        .request_with_cookies(Request::get(path).body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    (status, body_text(response).await)
}

/// The `_token` of the first button form on `html` whose action input is
/// `action`: what a browser would post back for that button.
fn button_fields(html: &str, action: &str) -> Vec<(String, String)> {
    let needle = format!("name=\"action\" value=\"{action}\"");
    let at = html
        .find(&needle)
        .unwrap_or_else(|| panic!("no {action} button on the page: {html}"));
    let start = html[..at].rfind("<form").expect("the button's form");
    let end = at + html[at..].find("</form>").expect("the form's end");
    html[start..end]
        .split("<input")
        .skip(1)
        .map(|rest| &rest[..rest.find('>').unwrap_or(rest.len())])
        .filter(|tag| tag.contains("type=\"hidden\""))
        .filter_map(|tag| {
            let attr = |n: &str| {
                let needle = format!("{n}=\"");
                let s = tag.find(&needle)? + needle.len();
                Some(tag[s..s + tag[s..].find('"')?].to_string())
            };
            Some((attr("name")?, attr("value").unwrap_or_default()))
        })
        .collect()
}

async fn post_action(
    cookies: &str,
    group: Uuid,
    fields: Vec<(String, String)>,
) -> axum::response::Response {
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(fields)
        .finish();
    app()
        .request_with_cookies(
            Request::post(format!("/group/{group}/action"))
                .header("content-type", "application/x-www-form-urlencoded")
                .body(Body::from(body))
                .unwrap(),
            cookies,
        )
        .await
}

/// Press the button `action` on `page`, as a browser would.
async fn press(cookies: &str, page: &str, group: Uuid, action: &str) -> StatusCode {
    let (_, html) = get(cookies, page).await;
    post_action(cookies, group, button_fields(&html, action))
        .await
        .status()
}

#[test]
fn an_open_group_is_joined_and_left_with_buttons_and_no_javascript() {
    run_test(async {
        let w = world("open", JoinPolicy::Open, GroupVisibility::Public).await;
        let (manager, _, manager_name) = w.user("mgr").await;
        let (joiner, joiner_cookies, joiner_name) = w.user("joiner").await;
        let g = w.group(&manager).await;
        let page = format!("/group/{g}");

        let (status, html) = get(&joiner_cookies, &page).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(html.contains("Join this group"));
        assert!(html.contains("<form method=\"post\""));
        assert!(!html.contains("Leave this group"));

        // A button without its token is refused.
        let refused = post_action(&joiner_cookies, g, vec![("action".into(), "join".into())]).await;
        assert_eq!(refused.status(), StatusCode::FORBIDDEN);
        assert_eq!(
            app().state.groups().membership(g, joiner.id).await.unwrap(),
            None
        );

        let status = press(&joiner_cookies, &page, g, "join").await;
        assert!(status.is_redirection(), "{status}");
        assert_eq!(
            app().state.groups().membership(g, joiner.id).await.unwrap(),
            Some(MemberState::Active)
        );
        let (_, html) = get(&joiner_cookies, &page).await;
        assert!(html.contains("Leave this group"));

        // The members tab lists both, with their roles and states.
        let (_, members) = get(&joiner_cookies, &format!("/group/{g}/members")).await;
        assert!(members.contains(&manager_name), "{members}");
        assert!(members.contains(&joiner_name));
        assert!(members.contains("manager"));
        assert!(members.contains("active"));

        let status = press(&joiner_cookies, &page, g, "leave").await;
        assert!(status.is_redirection());
        assert_eq!(
            app().state.groups().membership(g, joiner.id).await.unwrap(),
            None
        );
    });
}

#[test]
fn a_request_is_approved_from_the_members_tab() {
    run_test(async {
        let w = world("req", JoinPolicy::Request, GroupVisibility::Public).await;
        let (manager, manager_cookies, _) = w.user("mgr").await;
        let (asker, asker_cookies, asker_name) = w.user("asker").await;
        let g = w.group(&manager).await;
        let page = format!("/group/{g}");

        let (_, html) = get(&asker_cookies, &page).await;
        assert!(html.contains("Ask to join"));
        assert!(
            press(&asker_cookies, &page, g, "join")
                .await
                .is_redirection()
        );
        assert_eq!(
            app().state.groups().membership(g, asker.id).await.unwrap(),
            Some(MemberState::Pending)
        );
        let (_, html) = get(&asker_cookies, &page).await;
        assert!(html.contains("waiting for approval"));
        // Pending is not a member: no member only content yet, and the count
        // stays at the creator.
        assert!(html.contains("<dd>1"));

        // The administrator sees the request, with its state, and approves it.
        let members_page = format!("/group/{g}/members");
        let (_, html) = get(&manager_cookies, &members_page).await;
        assert!(html.contains(&asker_name));
        assert!(html.contains("pending"));
        let mut fields = button_fields(&html, "approve");
        assert!(
            fields
                .iter()
                .any(|(n, v)| n == "user" && v == &asker.id.to_string())
        );
        fields.push(("x".into(), "y".into()));
        let status = post_action(&manager_cookies, g, fields).await.status();
        assert!(status.is_redirection(), "{status}");
        assert_eq!(
            app().state.groups().membership(g, asker.id).await.unwrap(),
            Some(MemberState::Active)
        );

        // The person who asked may not approve anyone.
        let (_, html) = get(&manager_cookies, &members_page).await;
        assert!(!html.contains("name=\"action\" value=\"approve\""));
        let (_, theirs) = get(&asker_cookies, &members_page).await;
        assert!(!theirs.contains("name=\"action\" value=\"remove\""));
    });
}

#[test]
fn an_invitation_is_answered_from_my_groups_and_a_private_group_is_hidden() {
    run_test(async {
        let w = world("inv", JoinPolicy::Invite, GroupVisibility::Private).await;
        let (manager, manager_cookies, _) = w.user("mgr").await;
        let (invitee, invitee_cookies, _) = w.user("invitee").await;
        let (_, outsider_cookies, _) = w.user("outsider").await;
        let g = w.group(&manager).await;

        // A private group is a 404 to an outsider, the invited one included.
        let page = format!("/group/{g}");
        assert_eq!(get(&outsider_cookies, &page).await.0, StatusCode::NOT_FOUND);
        assert_eq!(get("", &page).await.0, StatusCode::NOT_FOUND);

        // The invitation is made on the members tab, through the form pipeline.
        let members = format!("/group/{g}/members");
        let (_, html) = get(&manager_cookies, &members).await;
        let form = common::form_fields(&html, "trovato_groups_invite");
        let invitee_name = format!("invitee{}", w.marker);
        let body = format!("{form}&who={invitee_name}");
        let response = app()
            .request_with_cookies(
                Request::post(format!("/group/{g}/invite"))
                    .header("content-type", "application/x-www-form-urlencoded")
                    .body(Body::from(body))
                    .unwrap(),
                &manager_cookies,
            )
            .await;
        assert!(
            response.status().is_redirection(),
            "{}",
            body_text(response).await
        );
        assert_eq!(
            app()
                .state
                .groups()
                .membership(g, invitee.id)
                .await
                .unwrap(),
            Some(MemberState::Invited)
        );

        // Still an outsider, still a 404, but the invitation is on My groups.
        assert_eq!(get(&invitee_cookies, &page).await.0, StatusCode::NOT_FOUND);
        let (status, mine) = get(&invitee_cookies, "/my-groups").await;
        assert_eq!(status, StatusCode::OK);
        assert!(mine.contains("Invitations (1)"), "{mine}");
        assert!(mine.contains("Accept the invitation"));
        assert!(mine.contains("Decline the invitation"));

        assert!(
            press(&invitee_cookies, "/my-groups", g, "accept")
                .await
                .is_redirection()
        );
        assert_eq!(
            app()
                .state
                .groups()
                .membership(g, invitee.id)
                .await
                .unwrap(),
            Some(MemberState::Active)
        );
        assert_eq!(get(&invitee_cookies, &page).await.0, StatusCode::OK);
        let (_, mine) = get(&invitee_cookies, "/my-groups").await;
        assert!(mine.contains("Member of (1)"));
    });
}

#[test]
fn the_directory_and_the_roles_screen_render() {
    run_test(async {
        let w = world("dir", JoinPolicy::Open, GroupVisibility::Public).await;
        let (manager, _, _) = w.user("mgr").await;
        let g = w.group(&manager).await;
        let (_, visitor_cookies, _) = w.user("visitor").await;

        let (status, html) = get(&visitor_cookies, "/groups").await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains(&format!("/group/{g}")), "{html}");
        assert!(html.contains("UI team"));

        // The type administration is for `administer group types`.
        let roles = format!("/admin/structure/group-types/{}/roles", w.group_type);
        let denied = get(&visitor_cookies, &roles).await.0;
        assert!(
            denied == StatusCode::FORBIDDEN || denied == StatusCode::NOT_FOUND,
            "{denied}"
        );
        let name = format!("adm{}", w.marker);
        app()
            .create_test_admin(&name, "test-password-123", &format!("{name}@example.com"))
            .await;
        let id = common::user_id_of(app(), &name).await;
        w.users.lock().unwrap().push(id);
        let admin_cookies = app().login(&name, "test-password-123").await;
        let (status, html) = get(&admin_cookies, &roles).await;
        assert_eq!(status, StatusCode::OK, "{html}");
        assert!(html.contains("What each role may do"));
        assert!(html.contains("manager"));
        let (status, html) = get(&admin_cookies, "/admin/structure/group-types").await;
        assert_eq!(status, StatusCode::OK);
        assert!(html.contains(&w.group_type));
    });
}

/// The directory names the network's group types only: a type one site owns
/// is that site's alone and never offered on the network's directory.
#[test]
fn the_directory_never_names_a_sites_own_group_type() {
    run_test(async {
        let w = world("sitetype", JoinPolicy::Open, GroupVisibility::Public).await;
        let (_, visitor_cookies, _) = w.user("visitor").await;
        let site = Uuid::now_v7();
        let own = format!("{}own", w.marker);
        let db = app().db.clone();
        sqlx::query("INSERT INTO tenant (id, name, machine_name) VALUES ($1, $2, $2)")
            .bind(site)
            .bind(format!("b298ui-{}", site.simple()))
            .execute(&db)
            .await
            .expect("create a site");
        // Deleting the site deletes the type it owns.
        defer_cleanup(move || async move {
            let _ = sqlx::query("DELETE FROM tenant WHERE id = $1")
                .bind(site)
                .execute(&db)
                .await;
        });
        let mut config =
            serde_json::to_value(GroupType::new(&own, "Site only", GroupVisibility::Public))
                .expect("serialize a group type");
        if let Some(obj) = config.as_object_mut() {
            obj.remove("machine_name");
            obj.remove("label");
        }
        sqlx::query(
            "INSERT INTO group_type (machine_name, label, config, tenant_id, created, changed) \
             VALUES ($1, $2, $3, $4, 0, 0)",
        )
        .bind(&own)
        .bind(format!("Label {own}"))
        .bind(&config)
        .bind(site)
        .execute(&app().db)
        .await
        .expect("a site's own group type");

        let (status, html) = get(&visitor_cookies, "/groups").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            html.contains(&format!("/groups?type={}", w.group_type)),
            "the network type is offered: {html}"
        );
        assert!(
            !html.contains(&own),
            "the network's directory names a site's own type: {html}"
        );
    });
}
