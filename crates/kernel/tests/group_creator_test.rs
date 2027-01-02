#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Whoever creates a group becomes its member and manager (BG128).
//!
//! A group is an item, so it is created wherever items are: the item form,
//! the API and its tools, a plugin's `save-item`, a clone. Each of those must
//! leave what `GroupService::create_group` leaves: the creator as the first
//! active member with the type's creator roles, a member count of 1 and one
//! `create` event.
//!
//! The groups are made through the real router (and, for the plugin route,
//! the real `test_item_writer` wasm), and read back through the real
//! `trovato_groups` pages. `trovato_groups` is `default_enabled = false`, so
//! each app here is built with its status row enabled, as `group_ui_test`
//! does. Requires Postgres, Redis and the built plugins.

mod common;

use std::sync::{Arc, Mutex, OnceLock};

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, extract_cookies, run_test};
use serde_json::json;
use trovato_kernel::group::{
    GroupError, GroupRole, GroupType, GroupVisibility, JoinPolicy, MemberState, RoleScope,
};
use trovato_kernel::host::group as host_group;
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{CreateItem, User};
use trovato_kernel::services::site_roles;
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use uuid::Uuid;

const PLUGIN: &str = "trovato_groups";
const WRITER: &str = "test_item_writer";
const PASSWORD: &str = "test-password-123";
const NETWORK_HOST: &str = "network.bg128-groups.invalid";
const BASE_DOMAIN: &str = "bg128-groups.invalid";
const AUTH: &str = "authenticated user";

/// One turn at the `trovato_groups` status row, across every file that moves
/// it, held from reading the row until it is put back.
static GROUPS_TURN: common::SiteLock = common::SiteLock::new("plugin_trovato_groups");

static SINGLE_APP: OnceLock<TestApp> = OnceLock::new();
static HOST_APP: OnceLock<TestApp> = OnceLock::new();

// ---------------------------------------------------------------------------
// The apps
// ---------------------------------------------------------------------------

async fn plugin_row(pool: &sqlx::PgPool) -> Option<serde_json::Value> {
    sqlx::query_scalar("SELECT to_jsonb(p) FROM plugin_status p WHERE name = $1")
        .bind(PLUGIN)
        .fetch_optional(pool)
        .await
        .expect("read the plugin status row")
}

/// Put the plugin's status row back as [`plugin_row`] found it.
async fn restore_plugin_row(pool: &sqlx::PgPool, prior: Option<&serde_json::Value>) {
    match prior {
        Some(row) => sqlx::query(
            "UPDATE plugin_status p SET (status, version, installed_at, updated_at, \
             tap_install_called) = (r.status, r.version, r.installed_at, r.updated_at, \
             r.tap_install_called) \
             FROM jsonb_populate_record(NULL::plugin_status, $1) r WHERE p.name = $2",
        )
        .bind(row)
        .bind(PLUGIN),
        None => sqlx::query("DELETE FROM plugin_status WHERE name = $1").bind(PLUGIN),
    }
    .execute(pool)
    .await
    .expect("restore the plugin status row");
}

async fn build_app(host_mode: bool) -> TestApp {
    trovato_test_utils::env::load_dotenv();
    let database_url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set");
    common::ensure_database_migrated(&database_url).await;
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(2)
        .connect(&database_url)
        .await
        .expect("connect for fixture setup");
    let app = GROUPS_TURN
        .hold_while(async {
            let prior = plugin_row(&pool).await;
            trovato_kernel::plugin::status::install_plugin(&pool, PLUGIN, "0.106.0")
                .await
                .unwrap_or_else(|e| panic!("failed to install '{PLUGIN}': {e:#}"));
            // On its own task, so a panic while building still puts the row back.
            let built = tokio::spawn(TestApp::with_config(move |config| {
                if std::env::var_os("PLUGINS_DIR").is_none() {
                    config.plugins_dirs = vec![common::project_root().join("plugins")];
                }
                if host_mode {
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                    config.database_max_connections = 8;
                }
            }))
            .await;
            restore_plugin_row(&pool, prior.as_ref()).await;
            built.unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()))
        })
        .await;
    pool.close().await;
    app.state.groups().set_event_probe(Arc::new(|json, tenant| {
        let event = serde_json::from_str(json).expect("an event is JSON");
        EVENTS.lock().unwrap().push((event, tenant));
    }));
    app
}

fn app_of(cell: &'static OnceLock<TestApp>, host_mode: bool) -> &'static TestApp {
    cell.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app(host_mode)))
            .join()
            .expect("test app init thread panicked")
    })
}

fn single_app() -> &'static TestApp {
    app_of(&SINGLE_APP, false)
}

fn host_app() -> &'static TestApp {
    app_of(&HOST_APP, true)
}

/// Every membership event this binary's services emitted, with the tenant
/// scope each ran in.
static EVENTS: Mutex<Vec<(serde_json::Value, Option<Uuid>)>> = Mutex::new(Vec::new());

fn events_of(group: Uuid) -> Vec<(serde_json::Value, Option<Uuid>)> {
    let id = group.to_string();
    EVENTS
        .lock()
        .unwrap()
        .iter()
        .filter(|(e, _)| e["group_id"] == id.as_str())
        .cloned()
        .collect()
}

// ---------------------------------------------------------------------------
// Fixtures
// ---------------------------------------------------------------------------

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

fn role(name: &str, scope: RoleScope, admin: bool, perms: &[&str]) -> GroupRole {
    GroupRole {
        name: name.to_string(),
        label: name.to_string(),
        scope,
        site_roles: match scope {
            RoleScope::Individual => vec![],
            _ => vec![AUTH.to_string()],
        },
        admin,
        permissions: perms.iter().map(|p| p.to_string()).collect(),
    }
}

/// A group type whose creators become `manager` and `editor`.
fn group_type(name: &str, visibility: GroupVisibility, policy: JoinPolicy) -> GroupType {
    let mut t = GroupType::new(name, "BG128 team", visibility);
    t.join_policy = policy;
    t.creator_roles = vec!["manager".to_string(), "editor".to_string()];
    t.roles = vec![
        role("member", RoleScope::Insider, false, &["view group"]),
        role("editor", RoleScope::Individual, false, &["view content"]),
        role("manager", RoleScope::Individual, true, &[]),
    ];
    if visibility == GroupVisibility::Public {
        t.roles
            .push(role("visitor", RoleScope::Outsider, false, &["view group"]));
    }
    t
}

/// Remove, when the test ends, the group type `name`, its groups and its
/// item type.
fn own_type(app: &'static TestApp, name: &str) {
    let (db, name) = (app.db.clone(), name.to_string());
    defer_cleanup(move || async move {
        let _ = app.state.groups().delete_type(&name).await;
        sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(&name)
            .execute(&db)
            .await
            .ok();
        let _ = common::remove_type(&db, &name).await;
        // A site that another test makes meanwhile has copies, which go with it.
        let left: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM item WHERE type = $1) \
             + (SELECT COUNT(*) FROM group_type WHERE machine_name = $1 AND tenant_id IS NULL) \
             + (SELECT COUNT(*) FROM item_type WHERE type = $1)",
        )
        .bind(&name)
        .fetch_one(&db)
        .await
        .unwrap_or(-1);
        assert_eq!(left, 0, "the test left rows behind");
    });
}

/// A stored private or public group type on the single site.
async fn saved_type(tag: &str, visibility: GroupVisibility, policy: JoinPolicy) -> GroupType {
    let app = single_app();
    let name = format!("bg128{tag}{}", suffix());
    own_type(app, &name);
    let t = group_type(&name, visibility, policy);
    app.state
        .groups()
        .save_type(&t)
        .await
        .expect("save the type");
    t
}

struct Person {
    id: Uuid,
    name: String,
    cookies: String,
}

/// An account, removed when the test ends.
async fn account(app: &'static TestApp, tag: &str) -> (Uuid, String) {
    let name = format!("bg128{tag}{}", suffix());
    app.create_test_user(&name, PASSWORD, &format!("{name}@example.com"))
        .await;
    let id = common::user_id_of(app, &name).await;
    let db = app.db.clone();
    defer_cleanup(move || async move {
        sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await
            .ok();
    });
    (id, name)
}

/// A signed in person on the single site holding `permissions`.
async fn person(tag: &str, permissions: &[&str]) -> Person {
    let app = single_app();
    let (id, name) = account(app, tag).await;
    if !permissions.is_empty() {
        common::grant_via_role(app, id, permissions).await;
    }
    let cookies = app.login(&name, PASSWORD).await;
    Person { id, name, cookies }
}

/// Someone who may create and publish groups of type `t`.
async fn founder(tag: &str, t: &GroupType) -> Person {
    let create = format!("create {} content", t.machine_name);
    person(tag, &["access content", "publish content", &create]).await
}

/// The context a request of `who` runs with.
async fn context_of(app: &TestApp, id: Uuid) -> UserContext {
    let user = User::find_by_id(&app.db, id)
        .await
        .expect("load the account")
        .expect("the account exists");
    app.state
        .permissions()
        .user_context_fresh(&user)
        .await
        .expect("the account's context")
}

fn create_input(item_type: &str, title: &str, author: Uuid) -> CreateItem {
    CreateItem {
        item_type: item_type.to_string(),
        title: title.to_string(),
        author_id: author,
        status: Some(1),
        promote: Some(0),
        sticky: Some(0),
        fields: Some(json!({})),
        stage_id: Some(LIVE_STAGE_ID),
        language: None,
        log: None,
    }
}

// ---------------------------------------------------------------------------
// Requests
// ---------------------------------------------------------------------------

async fn text_of(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).into_owned()
}

async fn get(app: &TestApp, host: Option<&str>, cookies: &str, path: &str) -> (StatusCode, String) {
    let mut request = Request::get(path).header(header::ACCEPT, "text/html");
    if let Some(host) = host {
        request = request.header(header::HOST, host);
    }
    let response = app
        .request_with_cookies(request.body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    (status, text_of(response).await)
}

async fn post_form(
    app: &TestApp,
    host: Option<&str>,
    cookies: &str,
    path: &str,
    body: String,
) -> (StatusCode, String) {
    let mut request = Request::post(path)
        .header(header::ACCEPT, "text/html")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
    if let Some(host) = host {
        request = request.header(header::HOST, host);
    }
    let response = app
        .request_with_cookies(request.body(Body::from(body)).unwrap(), cookies)
        .await;
    let status = response.status();
    (status, text_of(response).await)
}

/// Open the item form for `item_type` and post it back with `title`,
/// published: what a browser does. The answer.
async fn post_item_form(
    app: &TestApp,
    host: Option<&str>,
    cookies: &str,
    item_type: &str,
    title: &str,
) -> (StatusCode, String) {
    let path = format!("/item/add/{item_type}");
    let (status, html) = get(app, host, cookies, &path).await;
    assert_eq!(status, StatusCode::OK, "GET {path}: {html}");
    let at = html.find(r#"name="_form_build_id""#).expect("an item form");
    let form = &html[html[..at].rfind("<form").expect("its form")..];
    let field = |name: &str| {
        let value = common::input_value_in(form, name).expect("the form's token");
        format!("{name}={}", urlencoding::encode(&value))
    };
    let body = format!(
        "{}&{}&title={}&status=1",
        field("_token"),
        field("_form_build_id"),
        urlencoding::encode(title)
    );
    post_form(app, host, cookies, &path, body).await
}

async fn created_with_form(
    app: &TestApp,
    host: Option<&str>,
    cookies: &str,
    item_type: &str,
    title: &str,
) -> Uuid {
    let (status, body) = post_item_form(app, host, cookies, item_type, title).await;
    assert!(
        status.is_redirection(),
        "the form saves the group: {status} {body}"
    );
    titled(app, item_type, title).await.expect("the group")
}

async fn titled(app: &TestApp, item_type: &str, title: &str) -> Option<Uuid> {
    sqlx::query_scalar("SELECT id FROM item WHERE type = $1 AND title = $2")
        .bind(item_type)
        .bind(title)
        .fetch_optional(&app.db)
        .await
        .expect("find the group")
}

/// Press "remove" beside `member` on `group`'s members tab.
async fn press_remove(
    app: &TestApp,
    host: Option<&str>,
    cookies: &str,
    group: Uuid,
    member: Uuid,
) -> StatusCode {
    let page = format!("/group/{group}/members");
    let (status, html) = get(app, host, cookies, &page).await;
    assert_eq!(status, StatusCode::OK, "{page}: {html}");
    let form = html
        .split("<form")
        .find(|f| {
            f.contains(r#"name="action" value="remove""#) && f.contains(&format!("\"{member}\""))
        })
        .unwrap_or_else(|| panic!("no remove button for {member}: {html}"));
    let token = common::input_value_in(form, "_token").expect("the button's token");
    let body = format!(
        "_token={}&action=remove&user={member}&next={page}",
        urlencoding::encode(&token)
    );
    post_form(app, host, cookies, &format!("/group/{group}/action"), body)
        .await
        .0
}

// ---------------------------------------------------------------------------
// What a group holds
// ---------------------------------------------------------------------------

/// The memberships of `group`: who, in what state, whose the row is, with
/// which roles.
async fn members(app: &TestApp, group: Uuid) -> Vec<(Uuid, String, Option<Uuid>, Vec<String>)> {
    sqlx::query_as(
        "SELECT r.target_id, r.state, r.owner_id, \
                ARRAY(SELECT m.role::text FROM group_membership_role m \
                      WHERE m.relationship_id = r.id ORDER BY m.role) \
         FROM group_relationship r WHERE r.group_id = $1 AND r.kind = 'member' \
         ORDER BY r.created, r.id",
    )
    .bind(group)
    .fetch_all(&app.db)
    .await
    .expect("read the memberships")
}

/// The stored member count, `None` with no counts row.
async fn member_count(app: &TestApp, group: Uuid) -> Option<i32> {
    sqlx::query_scalar("SELECT member_count FROM group_stats WHERE group_id = $1")
        .bind(group)
        .fetch_optional(&app.db)
        .await
        .expect("read the counts")
}

/// `group` holds `creator` alone: active, their own row, with the type's
/// creator roles, counted once and announced once.
async fn assert_founded(app: &TestApp, group: Uuid, creator: Uuid) {
    assert_eq!(
        members(app, group).await,
        vec![(
            creator,
            "active".to_string(),
            Some(creator),
            vec!["editor".to_string(), "manager".to_string()]
        )],
        "the creator is the one member, with the creator roles"
    );
    assert_eq!(member_count(app, group).await, Some(1), "the member count");
    let events = events_of(group);
    assert_eq!(events.len(), 1, "one membership event: {events:?}");
    let e = &events[0].0;
    assert_eq!(e["event"], "insert", "{e}");
    assert_eq!(e["kind"], "member", "{e}");
    assert_eq!(e["action"], "create", "{e}");
    assert_eq!(e["target_id"], creator.to_string(), "{e}");
    assert_eq!(e["state"], "active", "{e}");
    assert_eq!(e["roles"], json!(["editor", "manager"]), "{e}");
}

/// `group` has its counts row, at 0, and no member; nothing was announced.
async fn assert_memberless(app: &TestApp, group: Uuid) {
    assert_eq!(members(app, group).await, vec![], "no member");
    assert_eq!(member_count(app, group).await, Some(0), "the member count");
    assert!(events_of(group).is_empty(), "no membership event");
}

// ---------------------------------------------------------------------------
// Each route
// ---------------------------------------------------------------------------

#[test]
fn a_group_made_with_the_item_form_has_its_creator_as_manager() {
    run_test(async {
        let app = single_app();
        let t = saved_type("form", GroupVisibility::Public, JoinPolicy::Request).await;
        let creator = founder("form", &t).await;
        let g = created_with_form(app, None, &creator.cookies, &t.machine_name, "Form team").await;
        assert_founded(app, g, creator.id).await;
    });
}

#[test]
fn a_group_made_through_the_api_tool_has_its_creator_as_manager() {
    run_test(async {
        let app = single_app();
        let t = saved_type("tool", GroupVisibility::Public, JoinPolicy::Request).await;
        let creator = founder("tool", &t).await;
        let token = common::tool_token(app, creator.id).await;
        let (status, body) = common::call_tool(
            app,
            &token,
            "item_create",
            json!({"content_type": t.machine_name, "title": "Tool team", "status": 1}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let g = titled(app, &t.machine_name, "Tool team")
            .await
            .expect("the group");
        assert_founded(app, g, creator.id).await;
    });
}

/// Run the real `test_item_writer` as `user`: it calls `save-item`, bound to
/// `app`'s item service, for a new item of `item_type`. The item's id.
async fn plugin_saves(app: &TestApp, user: UserContext, item_type: &str, title: &str) -> Uuid {
    use trovato_kernel::plugin::{PluginConfig, PluginRuntime};
    use trovato_kernel::tap::{RequestServices, RequestState, TapDispatcher, TapRegistry};

    let mut runtime = PluginRuntime::new(&PluginConfig::default()).expect("plugin runtime");
    runtime
        .load_plugin(&common::project_root().join("plugins").join(WRITER))
        .expect("load the fixture; build it with scripts/ci-build-plugins.sh");
    let runtime = Arc::new(runtime);
    let dispatcher = TapDispatcher::new(
        Arc::clone(&runtime),
        Arc::new(TapRegistry::from_plugins(&runtime)),
    );
    let services =
        RequestServices::for_background(app.db.clone(), None, None, reqwest::Client::new())
            .with_plugin_runtime(runtime);
    services.set_item_service(app.state.items());
    let result = dispatcher
        .dispatch_to_plugin(
            "tap_queue_worker",
            &json!({"type": item_type, "title": title, "keep": true}).to_string(),
            WRITER,
            RequestState::new(user, services),
        )
        .await
        .expect("the plugin ran");
    let out: serde_json::Value = serde_json::from_str(&result.output).expect("its answer");
    out["id"]
        .as_str()
        .unwrap_or_else(|| panic!("the plugin's save-item was refused: {out}"))
        .parse()
        .expect("an item id")
}

/// The creator is made a member before the plugin sees the item, so a plugin
/// that adds them itself finds them there: nothing changes and nothing fails,
/// through the service or through the host call a plugin has.
#[test]
fn a_group_made_by_a_plugin_has_the_user_it_acts_for_as_manager() {
    run_test(async {
        let app = single_app();
        let t = saved_type("plug", GroupVisibility::Public, JoinPolicy::Open).await;
        let creator = founder("plug", &t).await;
        let ctx = context_of(app, creator.id).await;
        let g = plugin_saves(app, ctx.clone(), &t.machine_name, "Plugin team").await;
        assert_founded(app, g, creator.id).await;

        app.state
            .groups()
            .add_member(g, creator.id, MemberState::Active)
            .await
            .expect("adding the creator again is not an error");
        assert_founded(app, g, creator.id).await;

        let join = json!({"kind": "member", "target_id": creator.id}).to_string();
        let answer =
            host_group::add_relationship(app.state.tap_services(), &ctx, &g.to_string(), &join)
                .await
                .expect("a plugin that joins the creator to an open group is not refused");
        assert_eq!(answer, r#"{"action":"join"}"#);
        assert_founded(app, g, creator.id).await;
    });
}

#[test]
fn a_cloned_group_has_the_person_who_cloned_it_as_manager() {
    run_test(async {
        let app = single_app();
        let t = saved_type("clone", GroupVisibility::Public, JoinPolicy::Request).await;
        let creator = founder("clonea", &t).await;
        let source =
            created_with_form(app, None, &creator.cookies, &t.machine_name, "First team").await;
        let cloner = person("cloneb", &["access content", "administer content"]).await;
        let ctx = context_of(app, cloner.id).await;
        let copy = app
            .state
            .items()
            .clone_item(source, &ctx, false)
            .await
            .expect("clone the group");
        assert_founded(app, copy.id, cloner.id).await;
        assert_founded(app, source, creator.id).await;
    });
}

#[test]
fn the_member_is_who_creates_the_group_not_its_named_author() {
    run_test(async {
        let app = single_app();
        let t = saved_type("author", GroupVisibility::Public, JoinPolicy::Request).await;
        let create = format!("create {} content", t.machine_name);
        let creator = person(
            "authora",
            &[
                "access content",
                "administer content",
                "publish content",
                &create,
            ],
        )
        .await;
        let author = person("authorb", &[]).await;
        let token = common::tool_token(app, creator.id).await;
        let (status, body) = common::call_tool(
            app,
            &token,
            "item_create",
            json!({"content_type": t.machine_name, "title": "Ghost written", "status": 1,
                   "author_id": author.id}),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        let g = titled(app, &t.machine_name, "Ghost written")
            .await
            .expect("the group");
        let stored: Uuid = sqlx::query_scalar("SELECT author_id FROM item WHERE id = $1")
            .bind(g)
            .fetch_one(&app.db)
            .await
            .unwrap();
        assert_eq!(stored, author.id, "the named author is the author");
        assert_founded(app, g, creator.id).await;
    });
}

#[test]
fn create_group_still_gives_one_membership_and_one_event() {
    run_test(async {
        let app = single_app();
        let t = saved_type("svc", GroupVisibility::Private, JoinPolicy::Invite).await;
        let creator = founder("svc", &t).await;
        let ctx = context_of(app, creator.id).await;
        let g = app
            .state
            .groups()
            .create_group(&t.machine_name, "Service team", 1, &ctx)
            .await
            .expect("create the group")
            .id;
        assert_founded(app, g, creator.id).await;
    });
}

// ---------------------------------------------------------------------------
// What the creator can then do
// ---------------------------------------------------------------------------

/// The creator of the published private `group` opens it and its members tab
/// and removes `member`, whom the group is given here; `stranger` gets 404s.
async fn assert_runs_their_private_group(
    app: &TestApp,
    host: Option<&str>,
    group: Uuid,
    creator: &Person,
    member: &Person,
    stranger: &Person,
) {
    let pages = [
        format!("/item/{group}"),
        format!("/group/{group}"),
        format!("/group/{group}/members"),
    ];
    for path in &pages {
        let (status, html) = get(app, host, &creator.cookies, path).await;
        assert_eq!(status, StatusCode::OK, "the creator opens {path}: {html}");
        let (status, _) = get(app, host, &stranger.cookies, path).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "a stranger opens {path}");
    }
    let (_, html) = get(app, host, &creator.cookies, &pages[2]).await;
    assert!(html.contains(&creator.name), "the tab lists them: {html}");

    app.state
        .groups()
        .add_member(group, member.id, MemberState::Active)
        .await
        .expect("a second member");
    assert_eq!(member_count(app, group).await, Some(2));
    let status = press_remove(app, host, &creator.cookies, group, member.id).await;
    assert!(
        status.is_redirection(),
        "the creator removes them: {status}"
    );
    let left: Vec<Uuid> = members(app, group).await.into_iter().map(|m| m.0).collect();
    assert_eq!(left, vec![creator.id], "only the creator is left");
    assert_eq!(member_count(app, group).await, Some(1));
}

#[test]
fn the_creator_of_a_private_group_opens_it_and_removes_a_member() {
    run_test(async {
        let app = single_app();
        let t = saved_type("priv", GroupVisibility::Private, JoinPolicy::Invite).await;
        let creator = founder("priva", &t).await;
        let member = person("privb", &["access content"]).await;
        let stranger = person("privc", &["access content"]).await;
        let g =
            created_with_form(app, None, &creator.cookies, &t.machine_name, "Private team").await;
        assert_founded(app, g, creator.id).await;
        assert_runs_their_private_group(app, None, g, &creator, &member, &stranger).await;
    });
}

/// The grants a listing keeps for the creator are dropped when they create a
/// group: the group is in their next listing though they listed the type
/// just before.
#[test]
fn the_creators_cached_grants_are_dropped() {
    run_test(async {
        let app = single_app();
        let t = saved_type("grant", GroupVisibility::Private, JoinPolicy::Invite).await;
        let creator = founder("grant", &t).await;
        let ctx = context_of(app, creator.id).await;
        let rules = app.state.items().group_rules();
        let types = [t.machine_name.clone()];
        rules
            .predicate("view", &ctx, Some(&types))
            .await
            .expect("list the type")
            .expect("a private type has a predicate");
        assert!(
            rules.cached_grants(&ctx, &t.machine_name).await.is_some(),
            "the listing cached the creator's grants"
        );
        created_with_form(app, None, &creator.cookies, &t.machine_name, "Listed team").await;
        assert!(
            rules.cached_grants(&ctx, &t.machine_name).await.is_none(),
            "creating a group drops them"
        );
    });
}

// ---------------------------------------------------------------------------
// No member
// ---------------------------------------------------------------------------

#[test]
fn a_type_without_creator_membership_gives_its_groups_no_member() {
    run_test(async {
        let app = single_app();
        let mut t = saved_type("off", GroupVisibility::Public, JoinPolicy::Request).await;
        t.creator_membership = false;
        app.state.groups().save_type(&t).await.expect("turn it off");
        let creator = founder("off", &t).await;
        let g = created_with_form(app, None, &creator.cookies, &t.machine_name, "No one").await;
        assert_memberless(app, g).await;
    });
}

#[test]
fn a_background_create_gives_the_group_no_member() {
    run_test(async {
        let app = single_app();
        let t = saved_type("bg", GroupVisibility::Public, JoinPolicy::Request).await;
        let system = common::system_context(&app.db).await;
        assert!(system.is_background());
        // The `system` account acts for nobody; the anonymous row's context is
        // a service account that claims to be a person.
        for (who, ctx) in [
            ("system", system),
            ("service", UserContext::administrator(Uuid::nil(), vec![])),
        ] {
            let mut input = create_input(&t.machine_name, who, ctx.id);
            input.status = Some(0);
            let g = app
                .state
                .items()
                .create(input, &ctx)
                .await
                .expect("a background create")
                .id;
            assert_memberless(app, g).await;
        }
    });
}

#[test]
fn a_membership_that_cannot_be_written_leaves_no_group() {
    run_test(async {
        let app = single_app();
        let mut t = saved_type("fail", GroupVisibility::Public, JoinPolicy::Request).await;
        let creator = founder("fail", &t).await;
        // Stored past the service, a role name the membership's column cannot
        // hold: the item, its counts and the membership are written, then the
        // role is refused.
        t.creator_roles = vec!["r".repeat(65)];
        let mut config = serde_json::to_value(&t).unwrap();
        let fields = config.as_object_mut().unwrap();
        fields.remove("machine_name");
        fields.remove("label");
        sqlx::query("UPDATE group_type SET config = $2 WHERE machine_name = $1")
            .bind(&t.machine_name)
            .bind(&config)
            .execute(&app.db)
            .await
            .expect("store the config");
        app.state
            .items()
            .group_rules()
            .reload()
            .await
            .expect("reload");

        let (status, _) =
            post_item_form(app, None, &creator.cookies, &t.machine_name, "Never").await;
        assert!(status.is_server_error(), "the save fails: {status}");
        assert_eq!(titled(app, &t.machine_name, "Never").await, None);
        let rows: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM group_relationship WHERE target_id = $1")
                .bind(creator.id)
                .fetch_one(&app.db)
                .await
                .unwrap();
        assert_eq!(rows, 0, "no membership is left either");
    });
}

// ---------------------------------------------------------------------------
// A hosted site
// ---------------------------------------------------------------------------

struct Site {
    machine: String,
    id: Uuid,
    host: String,
}

/// A site made through the production service, removed with everything on it
/// when the test ends.
async fn site(label: &str) -> Site {
    use trovato_kernel::services::tenant_service;
    let app = host_app();
    let (owner, _) = account(app, &format!("{label}own")).await;
    let machine = format!("bg128-{label}-{}", suffix());
    let (db, name) = (app.db.clone(), machine.clone());
    defer_cleanup(move || async move {
        let tenant: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM tenant WHERE machine_name = $1")
                .bind(&name)
                .fetch_optional(&db)
                .await
                .ok()
                .flatten();
        let Some(tenant) = tenant else { return };
        for sql in [
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM group_type WHERE tenant_id = $1",
            "DELETE FROM site_item_type WHERE tenant_id = $1",
            "DELETE FROM user_tenant_role WHERE tenant_id = $1",
            "DELETE FROM user_tenant WHERE tenant_id = $1",
            "DELETE FROM role_permissions WHERE role_id IN (SELECT id FROM roles WHERE tenant_id = $1)",
            "DELETE FROM roles WHERE tenant_id = $1",
            "DELETE FROM tenant_domain WHERE tenant_id = $1",
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM users WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
        }
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
    });
    let created = tenant_service::create_site(
        &app.db,
        label,
        &machine,
        owner,
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create the site");
    let host = format!("{machine}.{BASE_DOMAIN}");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(&host).map(|t| t.id) != Some(created.tenant.id) {
        assert!(std::time::Instant::now() < deadline, "{host} never routed");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    Site {
        machine,
        id: created.tenant.id,
        host,
    }
}

/// A person with the site role `role` on `site`, signed in on its host.
async fn site_person(site: &Site, tag: &str, role: &str) -> Person {
    let app = host_app();
    let (_, name) = account(app, tag).await;
    app.put_account_on_host(&name, &site.host).await;
    site_roles::add_member(&app.db, &site.machine, &name, &[role])
        .await
        .expect("a member of the site");
    let ip = common::test_ip_for(&name);
    let response = app
        .request(
            Request::post("/user/login/json")
                .header(header::HOST, &site.host)
                .header(header::CONTENT_TYPE, "application/json")
                .header("x-forwarded-for", &ip)
                .body(Body::from(
                    json!({"username": name, "password": PASSWORD}).to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(
        response.status(),
        StatusCode::OK,
        "sign in on {}",
        site.host
    );
    let cookies = extract_cookies(&response);
    let id = common::user_id_of(app, &name).await;
    Person { id, name, cookies }
}

#[test]
fn on_a_hosted_site_the_creator_runs_their_group_and_no_other_site_sees_it() {
    run_test(async {
        let app = host_app();
        let a = site("a").await;
        let b = site("b").await;
        let on_a = Scope {
            tenant: a.id,
            network_host: false,
        };
        let name = format!("bg128host{}", suffix());
        let t = group_type(&name, GroupVisibility::Private, JoinPolicy::Invite);
        tenant_scope::scope(on_a, app.state.groups().save_type(&t))
            .await
            .expect("the site's own type");
        let create = format!("create {name} content");
        for site in [&a, &b] {
            site_roles::add_role(
                &app.db,
                &site.machine,
                "founder",
                &["access content", "publish content", &create],
            )
            .await
            .expect("a site role");
        }
        let creator = site_person(&a, "hosta", "founder").await;
        let member = site_person(&a, "hostb", "founder").await;
        let stranger = site_person(&a, "hostc", "founder").await;
        let elsewhere = site_person(&b, "hostd", "founder").await;

        let host = Some(a.host.as_str());
        let g = created_with_form(app, host, &creator.cookies, &name, "Site team").await;
        assert_founded(app, g, creator.id).await;
        assert_eq!(
            events_of(g)[0].1,
            Some(a.id),
            "the event runs in the site's scope"
        );
        let owners: Vec<Uuid> = sqlx::query_scalar(
            "SELECT tenant_id FROM group_relationship WHERE group_id = $1 \
             UNION ALL SELECT tenant_id FROM item WHERE id = $1",
        )
        .bind(g)
        .fetch_all(&app.db)
        .await
        .unwrap();
        assert_eq!(owners, vec![a.id, a.id], "the rows are the site's");

        assert_runs_their_private_group(app, host, g, &creator, &member, &stranger).await;

        // The second site has neither the type nor the group.
        for path in [
            format!("/item/add/{name}"),
            format!("/item/{g}"),
            format!("/group/{g}"),
            format!("/group/{g}/members"),
        ] {
            let (status, _) = get(app, Some(&b.host), &elsewhere.cookies, &path).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{path} on the second site");
        }
        let on_b: i64 = sqlx::query_scalar(
            "SELECT (SELECT COUNT(*) FROM group_relationship WHERE tenant_id = $1) \
             + (SELECT COUNT(*) FROM item WHERE tenant_id = $1 AND type = $2)",
        )
        .bind(b.id)
        .bind(&name)
        .fetch_one(&app.db)
        .await
        .unwrap();
        assert_eq!(on_b, 0, "nothing is stored on the second site");
    });
}

// ---------------------------------------------------------------------------
// Ordinary items
// ---------------------------------------------------------------------------

/// The text of every statement sqlx runs.
struct Statements(Arc<Mutex<Vec<String>>>);

struct StatementText(String);

impl tracing::field::Visit for StatementText {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if matches!(field.name(), "summary" | "db.statement") {
            self.0.push_str(value);
        }
    }
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if matches!(field.name(), "summary" | "db.statement") {
            self.0.push_str(&format!("{value:?}"));
        }
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Statements {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if event.metadata().target() == "sqlx::query" {
            let mut text = StatementText(String::new());
            event.record(&mut text);
            self.0.lock().unwrap().push(text.0);
        }
    }
}

/// Creating an item that is not a group reads nothing about groups: whether
/// its type is a group type is answered from this server's copy.
#[test]
fn an_ordinary_item_runs_no_group_statement() {
    use tracing::instrument::WithSubscriber;
    use tracing_subscriber::layer::SubscriberExt;
    run_test(async {
        let app = single_app();
        // A group type on the site, so the question is a real one.
        let t = saved_type("plain", GroupVisibility::Public, JoinPolicy::Request).await;
        let ordinary = format!("bg128doc{}", suffix());
        own_type(app, &ordinary);
        app.state
            .content_types()
            .create(&ordinary, "Doc", None, json!({"fields": []}))
            .await
            .expect("an ordinary type");
        let creator = founder("plain", &t).await;
        let ctx = context_of(app, creator.id).await;

        common::scoped_subscribers_see_every_callsite();
        let create = async |item_type: &str| {
            let seen = Arc::new(Mutex::new(Vec::new()));
            let subscriber = tracing_subscriber::registry().with(Statements(seen.clone()));
            app.state
                .items()
                .create(create_input(item_type, "Counted", creator.id), &ctx)
                .with_subscriber(subscriber)
                .await
                .expect("create");
            seen.lock().unwrap().clone()
        };
        create(&ordinary).await;
        let plain = create(&ordinary).await;
        println!("an ordinary create runs {} statements", plain.len());
        assert!(!plain.is_empty(), "the capture sees the statements");
        let about_groups: Vec<&String> = plain
            .iter()
            .filter(|s| {
                [
                    "group_type",
                    "group_relationship",
                    "group_stats",
                    "service_kind",
                ]
                .iter()
                .any(|table| s.contains(table))
            })
            .collect();
        assert!(about_groups.is_empty(), "{about_groups:#?}");
        let group = create(&t.machine_name).await;
        assert!(
            group.iter().any(|s| s.contains("group_relationship")),
            "the capture would see a membership: {group:#?}"
        );
    });
}

/// A member the group's type would refuse is refused as before: joining a
/// group one is already in is an error to the service's own callers.
#[test]
fn joining_twice_is_still_refused_by_the_service() {
    run_test(async {
        let app = single_app();
        let t = saved_type("twice", GroupVisibility::Public, JoinPolicy::Open).await;
        let creator = founder("twice", &t).await;
        let ctx = context_of(app, creator.id).await;
        let g = created_with_form(app, None, &creator.cookies, &t.machine_name, "Open team").await;
        let refused = app
            .state
            .groups()
            .join(g, &ctx)
            .await
            .expect_err("already a member");
        assert_eq!(
            refused.downcast_ref::<GroupError>(),
            Some(&GroupError::AlreadyMember)
        );
    });
}
