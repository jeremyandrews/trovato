#![allow(clippy::unwrap_used, clippy::expect_used)]
//! A hosted site's group directory and content tab (BG118).
//!
//! On a site's own host `/groups` lists the site's own groups, those of its
//! copies of the main site's types among them, with their member and item counts, and a group's
//! content tab lists its items with a pager. Nothing of another site appears:
//! two sites here each own a group type of the same machine name, with
//! groups, members and items. A private group shows to its members only, and
//! the network host's directory lists no site's own type.
//!
//! The pages are driven through the real wasm plugin and the real router.
//! `trovato_groups` is `default_enabled = false` and a server loads only the
//! plugins enabled when it starts, so the app is built with the plugin's
//! status row enabled, as `site_group_types_test` does, and the row is put
//! back as it was found as soon as the app is built.
//! Requires Postgres, Redis and `plugins/trovato_groups/trovato_groups.wasm`.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, defer_cleanup, extract_cookies, run_test};
use serde_json::json;
use trovato_kernel::group::{
    GroupContentType, GroupRole, GroupType, GroupVisibility, MemberState, RoleScope,
};
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::CreateItem;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::tap::UserContext;
use uuid::Uuid;

const PLUGIN: &str = "trovato_groups";
/// One turn at the `trovato_groups` status row, across every file that moves
/// it, held from reading the row until it is put back.
static GROUPS_TURN: common::SiteLock = common::SiteLock::new("plugin_trovato_groups");

const NETWORK_HOST: &str = "network.bg118-group-directory.invalid";
const BASE_DOMAIN: &str = "bg118-group-directory.invalid";
const PASSWORD: &str = "test-password-123";
/// Items on one page of a group's content tab.
const PAGE_SIZE: usize = 25;

static HOST_APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

/// The plugin's whole status row, every column, or `None` with no row.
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

/// A `host` mode app with the plugins of the tree loaded and `trovato_groups`
/// enabled, the plugin's status row put back as it was found once loaded.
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
                config.runtime.tenant_resolution = TenantResolution::Host;
                config.runtime.network_host = Some(NETWORK_HOST.to_string());
                config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                config.database_max_connections = 8;
                // The statement count test says which statements differ.
                config.runtime.profile_fingerprints = true;
            }))
            .await;
            restore_plugin_row(&pool, prior.as_ref()).await;
            let app = built.unwrap_or_else(|e| std::panic::resume_unwind(e.into_panic()));
            pool.close().await;
            app
        })
        .await
}

fn host_app() -> &'static TestApp {
    // Before the app runs a statement: a callsite first hit with no subscriber
    // can keep the interest it cached then, and a request in
    // `the_directory_costs_the_same_statements_for_one_group_as_for_fifty`
    // then counted no statement at all.
    count_statements();
    HOST_APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build_app()))
            .join()
            .expect("host mode test app init thread panicked")
    })
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

async fn text_of(response: axum::response::Response) -> String {
    let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
        .await
        .expect("read body");
    String::from_utf8_lossy(&bytes).replace("&#x2F;", "/")
}

/// `fut` run inside site `tenant`'s request scope, boxed: the scoped futures
/// of a whole test would not fit on the test thread's stack.
async fn on<F: std::future::Future>(tenant: Uuid, fut: F) -> F::Output {
    trovato_kernel::tenant_scope::scope(
        trovato_kernel::tenant_scope::Scope {
            tenant,
            network_host: false,
        },
        Box::pin(fut),
    )
    .await
}

/// The kernel's own authority, for the fixture's writes.
fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec![])
}

/// A network account, removed when the test ends.
async fn account(app: &TestApp, tag: &str) -> trovato_kernel::models::User {
    let name = format!("bg118_{tag}_{}", suffix());
    let mail = format!("{name}@bg118-group-directory.invalid");
    app.create_test_user(&name, PASSWORD, &mail).await;
    let user = trovato_kernel::models::User::find_by_name(&app.db, &name)
        .await
        .expect("load the account")
        .expect("the account exists");
    let (db, id) = (app.db.clone(), user.id);
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM group_relationship WHERE target_id = $1")
            .bind(id)
            .execute(&db)
            .await;
        let _ = sqlx::query("DELETE FROM users WHERE id = $1")
            .bind(id)
            .execute(&db)
            .await;
    });
    user
}

/// The session cookies of `name` signed in on `host`.
async fn login_as(app: &TestApp, host: &str, name: &str) -> String {
    app.put_account_on_host(name, host).await;
    app.state.lockout().clear_all(name).await.ok();
    let ip = common::test_ip_for(name);
    app.state.rate_limiter().reset("login", &ip).await.ok();
    let response = app
        .request(
            Request::post("/user/login/json")
                .header(header::HOST, host)
                .header("content-type", "application/json")
                .header("x-forwarded-for", &ip)
                .body(Body::from(
                    json!({ "username": name, "password": PASSWORD }).to_string(),
                ))
                .unwrap(),
        )
        .await;
    assert_eq!(response.status(), StatusCode::OK, "login on {host}");
    extract_cookies(&response)
}

/// GET `path` on `host`: the status, the body and the statements it ran.
async fn get_counted(
    app: &TestApp,
    host: &str,
    cookies: &str,
    path: &str,
) -> (StatusCode, String, u32, Vec<String>) {
    let request = Request::get(path)
        .header("accept", "text/html")
        .header(header::HOST, host);
    let response = app
        .request_with_cookies(request.body(Body::empty()).unwrap(), cookies)
        .await;
    let status = response.status();
    let (queries, statements) = response
        .extensions()
        .get::<trovato_kernel::telemetry::RequestProfileSnapshot>()
        .map_or((0, Vec::new()), |s| (s.queries, s.statements.clone()));
    (status, text_of(response).await, queries, statements)
}

/// GET `path` on `host`.
async fn get(app: &TestApp, host: &str, cookies: &str, path: &str) -> (StatusCode, String) {
    let (status, body, _, _) = get_counted(app, host, cookies, path).await;
    (status, body)
}

/// The network content type every group here holds, removed when the test
/// ends (after the sites, whose items are of it).
async fn doc_type(app: &'static TestApp) -> String {
    let name = format!("bg118d_{}", suffix());
    let (db, t) = (app.db.clone(), name.clone());
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(&t)
            .execute(&db)
            .await;
        let _ = common::remove_type(&db, &t).await;
    });
    app.state
        .content_types()
        .create(&name, "BG118 doc", None, json!({ "fields": [] }))
        .await
        .expect("create the doc type");
    name
}

/// A group type `name` holding `doc`: an outsider (the anonymous visitor
/// included) and a member view its groups and content, unless it is
/// private, which shuts outsiders out.
fn group_type(name: &str, label: &str, visibility: GroupVisibility, doc: &str) -> GroupType {
    let mut t = GroupType::new(name, label, visibility);
    // The fixture's authority is nobody's membership: the counts are the
    // members the test adds.
    t.creator_membership = false;
    t.content_types = vec![GroupContentType {
        item_type: doc.to_string(),
        cardinality: 1,
    }];
    t.roles = vec![
        GroupRole {
            name: "visitor".into(),
            label: "visitor".into(),
            scope: RoleScope::Outsider,
            site_roles: vec!["anonymous".into(), "authenticated".into()],
            admin: false,
            permissions: vec!["view group".into(), "view content".into()],
        },
        GroupRole {
            name: "member".into(),
            label: "member".into(),
            scope: RoleScope::Insider,
            site_roles: vec!["authenticated".into()],
            admin: false,
            permissions: vec!["view group".into(), "view content".into()],
        },
    ];
    t
}

/// A group type of the main site, removed when the test ends (after the sites).
/// A site made after it has a copy.
async fn network_type(app: &'static TestApp, t: GroupType) {
    let (db, name) = (app.db.clone(), t.machine_name.clone());
    defer_cleanup(move || async move {
        let _ = sqlx::query("DELETE FROM item WHERE type = $1")
            .bind(&name)
            .execute(&db)
            .await;
        let _ = app.state.groups().delete_type(&name).await;
        let _ = sqlx::query("DELETE FROM group_type WHERE machine_name = $1 AND tenant_id IS NULL")
            .bind(&name)
            .execute(&db)
            .await;
        let _ = common::remove_type(&db, &name).await;
    });
    app.state
        .groups()
        .save_type(&t)
        .await
        .expect("save a group type on the main site");
}

/// A site made through the production service, routed on its own host, and
/// removed with every row it holds when the test ends.
struct Site {
    id: Uuid,
    host: String,
}

async fn site(app: &'static TestApp, label: &str) -> Site {
    let owner = account(app, &format!("{label}owner")).await;
    let machine = format!("bg118-{label}-{}", suffix());
    let (db, m) = (app.db.clone(), machine.clone());
    defer_cleanup(move || async move {
        let tenant: Option<Uuid> =
            sqlx::query_scalar("SELECT id FROM tenant WHERE machine_name = $1")
                .bind(&m)
                .fetch_optional(&db)
                .await
                .ok()
                .flatten();
        let Some(tenant) = tenant else { return };
        for sql in [
            "DELETE FROM group_relationship WHERE tenant_id = $1",
            "DELETE FROM item WHERE tenant_id = $1",
            "DELETE FROM url_alias WHERE tenant_id = $1",
            "DELETE FROM group_type WHERE tenant_id = $1",
            "DELETE FROM site_item_type WHERE tenant_id = $1",
            "DELETE FROM user_tenant_role WHERE tenant_id = $1",
            "DELETE FROM user_tenant WHERE tenant_id = $1",
            "DELETE FROM role_permissions WHERE role_id IN (SELECT id FROM roles WHERE tenant_id = $1)",
            "DELETE FROM roles WHERE tenant_id = $1",
            "DELETE FROM users WHERE tenant_id = $1",
            "DELETE FROM tenant_domain WHERE tenant_id = $1",
            "DELETE FROM site_config WHERE tenant_id = $1",
            "DELETE FROM tenant WHERE id = $1",
        ] {
            let _ = sqlx::query(sql).bind(tenant).execute(&db).await;
        }
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::TenantDomains,
        );
        trovato_kernel::cache::generation::bump(
            trovato_kernel::cache::generation::CacheKind::GroupTypes,
        );
    });
    let created = trovato_kernel::services::tenant_service::create_site(
        &app.db,
        label,
        &machine,
        owner.id,
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create site");
    let host = format!("{machine}.{BASE_DOMAIN}");
    // Route the new domain now rather than wait for the directory's own
    // refresh. A refresh that read the table before the site existed may
    // still swap its older map in after this one, so read it again until the
    // host routes: each read sees the new row, and a stale swap is rare.
    let mut reads = 0;
    while app.state.tenant_domains().lookup(&host).map(|t| t.id) != Some(created.tenant.id) {
        reads += 1;
        assert!(reads <= 100, "{host} never routed");
        app.state
            .tenant_domains()
            .reload_from_db(&app.db)
            .await
            .expect("read the domains");
    }
    Site {
        id: created.tenant.id,
        host,
    }
}

/// A published group `title` of type `t` on `site`.
async fn group(app: &TestApp, site: Uuid, t: &str, title: &str) -> Uuid {
    on(site, app.state.groups().create_group(t, title, 1, &admin()))
        .await
        .expect("create a group")
        .id
}

/// `n` published items of `doc` in `group` on `site`, titled `{prefix} {i}`.
async fn items_in(
    app: &TestApp,
    site: Uuid,
    group: Uuid,
    doc: &str,
    prefix: &str,
    n: usize,
) -> Vec<String> {
    let mut titles = Vec::new();
    for i in 0..n {
        let title = format!("{prefix} {i:02}");
        let item = on(
            site,
            app.state.items().create(
                CreateItem {
                    item_type: doc.to_string(),
                    title: title.clone(),
                    author_id: Uuid::nil(),
                    status: Some(1),
                    promote: Some(0),
                    sticky: Some(0),
                    fields: Some(json!({})),
                    stage_id: Some(LIVE_STAGE_ID),
                    language: Some("en".to_string()),
                    log: Some("BG118 directory test".to_string()),
                },
                &admin(),
            ),
        )
        .await
        .expect("create an item")
        .id;
        on(site, app.state.groups().add_content(group, item))
            .await
            .expect("put the item in the group");
        titles.push(title);
    }
    titles
}

/// Make `user` an active member of `group` on `site`.
async fn member(app: &TestApp, site: Uuid, group: Uuid, user: Uuid) {
    app.put_account_on_tenant(user, site).await;
    on(
        site,
        app.state
            .groups()
            .add_member(group, user, MemberState::Active),
    )
    .await
    .expect("add a member");
}

/// The `(members, items)` the directory row of the group titled `title`
/// shows, or `None` when the page lists no such group.
fn row_counts(html: &str, title: &str) -> Option<(i64, i64)> {
    let at = html.find(&format!(">{title}</a></td>"))?;
    let rest = &html[at..];
    let cells: Vec<i64> = rest
        .split("<td>")
        .skip(1)
        .take(2)
        .map(|c| {
            c[..c.find("</td>").unwrap_or(0)]
                .trim()
                .parse()
                .unwrap_or(-1)
        })
        .collect();
    Some((cells[0], cells[1]))
}

/// The two sites of [`two_sites`] and what they hold.
struct World {
    a: Site,
    b: Site,
    /// The machine name both sites' own types share.
    shared: String,
    a_label: String,
    b_label: String,
    private_label: String,
    network_label: String,
    a_public: String,
    a_private: String,
    a_network: String,
    b_public: String,
    a_public_id: Uuid,
    a_private_id: Uuid,
    /// A's member of both of A's groups, signed in on A's host.
    member: String,
    /// Signed in on A's host, in no group.
    outsider: String,
}

/// Two sites that each own a public group type of the same machine name, A
/// also a private type and a group of its copy of the main site's, with groups, members
/// and items.
async fn two_sites(app: &'static TestApp, tag: &str) -> World {
    let sfx = suffix();
    let doc = doc_type(app).await;
    let network = format!("bg118n{tag}{sfx}");
    let network_label = format!("Network circles {sfx}");
    network_type(
        app,
        group_type(&network, &network_label, GroupVisibility::Public, &doc),
    )
    .await;
    let member_account = account(app, "member").await;
    let outsider_account = account(app, "outsider").await;
    let second_account = account(app, "second").await;
    let b_member_account = account(app, "bmember").await;
    let a = site(app, &format!("a{tag}")).await;
    let b = site(app, &format!("b{tag}")).await;

    let shared = format!("bg118s{tag}{sfx}");
    let private = format!("bg118p{tag}{sfx}");
    let a_label = format!("Alpha clubs {sfx}");
    let b_label = format!("Beta clubs {sfx}");
    let private_label = format!("Hidden circles {sfx}");
    on(
        a.id,
        app.state.groups().save_type(&group_type(
            &shared,
            &a_label,
            GroupVisibility::Public,
            &doc,
        )),
    )
    .await
    .expect("A's own type");
    on(
        a.id,
        app.state.groups().save_type(&group_type(
            &private,
            &private_label,
            GroupVisibility::Private,
            &doc,
        )),
    )
    .await
    .expect("A's private type");
    on(
        b.id,
        app.state.groups().save_type(&group_type(
            &shared,
            &b_label,
            GroupVisibility::Public,
            &doc,
        )),
    )
    .await
    .expect("B's own type of the same name");

    let a_public = format!("Alpha public {sfx}");
    let a_private = format!("Alpha private {sfx}");
    let a_network = format!("Alpha network {sfx}");
    let b_public = format!("Beta public {sfx}");
    let a_public_id = group(app, a.id, &shared, &a_public).await;
    let a_private_id = group(app, a.id, &private, &a_private).await;
    let a_network_id = group(app, a.id, &network, &a_network).await;
    let b_public_id = group(app, b.id, &shared, &b_public).await;

    // A's public group: two members, three items. A's group of its copy:
    // one item. B's: one member, one item.
    member(app, a.id, a_public_id, member_account.id).await;
    member(app, a.id, a_public_id, second_account.id).await;
    member(app, a.id, a_private_id, member_account.id).await;
    member(app, b.id, b_public_id, b_member_account.id).await;
    items_in(app, a.id, a_public_id, &doc, &format!("Alpha doc {sfx}"), 3).await;
    items_in(app, a.id, a_private_id, &doc, &format!("Hush doc {sfx}"), 1).await;
    items_in(
        app,
        a.id,
        a_network_id,
        &doc,
        &format!("Circle doc {sfx}"),
        1,
    )
    .await;
    items_in(app, b.id, b_public_id, &doc, &format!("Beta doc {sfx}"), 1).await;

    let member = login_as(app, &a.host, &member_account.name).await;
    let outsider = login_as(app, &a.host, &outsider_account.name).await;
    World {
        a,
        b,
        shared,
        a_label,
        b_label,
        private_label,
        network_label,
        a_public,
        a_private,
        a_network,
        b_public,
        a_public_id,
        a_private_id,
        member,
        outsider,
    }
}

/// Each site's `/groups`, signed out, lists its own public groups with their
/// member and item counts, its group of a copied type, and nothing of the
/// other site; the network host's lists no site's own type or group.
#[test]
fn each_sites_directory_lists_its_own_groups_with_their_counts() {
    run_test(async {
        let app = host_app();
        let w = two_sites(app, "d").await;

        let (status, html) = get(app, &w.a.host, "", "/groups").await;
        assert_eq!(status, StatusCode::OK, "A's directory: {html}");
        assert!(html.contains(&w.a_label), "A lists its own type: {html}");
        assert!(
            html.contains(&w.network_label),
            "A lists its copy of the main site's type: {html}"
        );
        assert_eq!(
            row_counts(&html, &w.a_public),
            Some((2, 3)),
            "A's public group with two members and three items: {html}"
        );
        assert_eq!(
            row_counts(&html, &w.a_network),
            Some((0, 1)),
            "A's group of its copy: {html}"
        );
        for absent in [&w.b_label, &w.b_public, &w.a_private] {
            assert!(!html.contains(absent.as_str()), "A lists {absent}: {html}");
        }

        let (status, html) = get(app, &w.b.host, "", "/groups").await;
        assert_eq!(status, StatusCode::OK, "B's directory: {html}");
        assert!(html.contains(&w.b_label), "B lists its own type: {html}");
        assert_eq!(
            row_counts(&html, &w.b_public),
            Some((1, 1)),
            "B's public group with one member and one item: {html}"
        );
        for absent in [
            &w.a_label,
            &w.private_label,
            &w.a_public,
            &w.a_private,
            &w.a_network,
        ] {
            assert!(!html.contains(absent.as_str()), "B lists {absent}: {html}");
        }

        // Filtered to the shared machine name, each site shows its own.
        let path = format!("/groups?type={}", w.shared);
        let (_, html) = get(app, &w.a.host, "", &path).await;
        assert!(
            html.contains(&w.a_public) && !html.contains(&w.b_public),
            "{html}"
        );
        let (_, html) = get(app, &w.b.host, "", &path).await;
        assert!(
            html.contains(&w.b_public) && !html.contains(&w.a_public),
            "{html}"
        );

        // The network host's directory lists no site's own type or group.
        let (status, html) = get(app, NETWORK_HOST, "", "/groups").await;
        assert_eq!(status, StatusCode::OK, "the network's directory: {html}");
        for absent in [
            &w.a_label,
            &w.b_label,
            &w.private_label,
            &w.a_public,
            &w.b_public,
            &w.a_private,
            &w.a_network,
        ] {
            assert!(
                !html.contains(absent.as_str()),
                "the network lists {absent}: {html}"
            );
        }
    });
}

/// A private group is absent for the anonymous visitor and a signed in non
/// member, and listed for its member.
#[test]
fn a_private_group_is_listed_for_its_members_only() {
    run_test(async {
        let app = host_app();
        let w = two_sites(app, "p").await;

        let (_, html) = get(app, &w.a.host, "", "/groups").await;
        assert!(!html.contains(&w.a_private), "anonymous sees it: {html}");
        let (_, html) = get(app, &w.a.host, &w.outsider, "/groups").await;
        assert!(
            html.contains(&w.a_public),
            "the outsider is signed in: {html}"
        );
        assert!(!html.contains(&w.a_private), "a non member sees it: {html}");
        let (_, html) = get(app, &w.a.host, &w.member, "/groups").await;
        assert_eq!(
            row_counts(&html, &w.a_private),
            Some((1, 1)),
            "the member sees it with its counts: {html}"
        );
        // Its content tab follows the same rule.
        let tab = format!("/group/{}/content", w.a_private_id);
        let (status, _) = get(app, &w.a.host, &w.outsider, &tab).await;
        assert_ne!(status, StatusCode::OK, "a non member opens its content");
        let (status, html) = get(app, &w.a.host, &w.member, &tab).await;
        assert_eq!(
            status,
            StatusCode::OK,
            "the member opens its content: {html}"
        );
        assert!(
            html.contains("Hush doc"),
            "the member sees its item: {html}"
        );
    });
}

/// A group's content tab lists its items, a page at a time, with a pager
/// that names the pages; another site's host does not show it.
#[test]
fn a_sites_group_content_tab_lists_its_items_with_a_pager() {
    run_test(async {
        let app = host_app();
        let w = two_sites(app, "c").await;
        let doc = sqlx::query_scalar::<_, String>(
            "SELECT type FROM item WHERE id IN (SELECT target_id FROM group_relationship \
             WHERE group_id = $1 AND kind = 'content') LIMIT 1",
        )
        .bind(w.a_public_id)
        .fetch_one(&app.db)
        .await
        .expect("the doc type");
        let paged = format!("Alpha paged {}", suffix());
        let paged_id = group(app, w.a.id, &w.shared, &paged).await;
        let titles = items_in(app, w.a.id, paged_id, &doc, &paged, PAGE_SIZE + 2).await;

        let tab = format!("/group/{paged_id}/content");
        let (status, first) = get(app, &w.a.host, "", &tab).await;
        assert_eq!(status, StatusCode::OK, "the content tab: {first}");
        let (status, second) = get(app, &w.a.host, "", &format!("{tab}?page=2")).await;
        assert_eq!(status, StatusCode::OK, "its second page: {second}");
        let on_first = titles.iter().filter(|t| first.contains(t.as_str())).count();
        let on_second = titles
            .iter()
            .filter(|t| second.contains(t.as_str()))
            .count();
        assert_eq!(
            (on_first, on_second),
            (PAGE_SIZE, 2),
            "items per page: {first}"
        );
        assert!(
            titles
                .iter()
                .all(|t| first.contains(t.as_str()) != second.contains(t.as_str())),
            "every item on exactly one page"
        );
        assert!(first.contains("Page 1 of 2"), "{first}");
        assert!(
            first.contains(&format!("{tab}?page=2")),
            "a next link: {first}"
        );
        assert!(second.contains("Page 2 of 2"), "{second}");
        assert!(
            second.contains(&format!("{tab}?page=1")),
            "a previous link: {second}"
        );

        // A's group is not B's: its tabs answer as missing there.
        let (status, html) = get(app, &w.b.host, "", &tab).await;
        assert_ne!(status, StatusCode::OK, "B shows A's group: {html}");
        assert!(!html.contains(&paged), "{html}");
        let (_, html) = get(app, &w.b.host, "", &format!("/group/{}", w.a_public_id)).await;
        assert!(!html.contains(&w.a_public), "{html}");
    });
}

/// A directory whose whole reply passes the plugin's 256 KiB buffer is still
/// listed, read a type at a time, and a page filtered to one type lists that
/// type's groups alone.
#[test]
fn a_directory_larger_than_one_reply_lists_every_group() {
    run_test(async {
        let app = host_app();
        let sfx = suffix();
        let doc = doc_type(app).await;
        let big = site(app, "big").await;
        // Each title is 255 characters, most of them four bytes long: about a
        // kilobyte a group in the reply, so the three types' 285 groups pass
        // 256 KiB while each type's 95 fit.
        const PER_TYPE: usize = 95;
        let names: Vec<String> = (0..3).map(|t| format!("bg118b{t}{sfx}")).collect();
        let mut titles: Vec<Vec<String>> = Vec::new();
        for (t, name) in names.iter().enumerate() {
            on(
                big.id,
                app.state.groups().save_type(&group_type(
                    name,
                    &format!("Big clubs {t} {sfx}"),
                    GroupVisibility::Public,
                    &doc,
                )),
            )
            .await
            .expect("the site's type");
            let mut of_type = Vec::new();
            for i in 0..PER_TYPE {
                let prefix = format!("Big {sfx} {t} {i:03} ");
                let fill = 255 - prefix.chars().count();
                let title = format!("{prefix}{}", "\u{1D50A}".repeat(fill));
                group(app, big.id, name, &title).await;
                of_type.push(prefix);
            }
            titles.push(of_type);
        }
        let reply: usize = titles
            .iter()
            .flatten()
            .map(|p| p.len() + (255 - p.chars().count()) * 4)
            .sum();
        assert!(reply > 256 * 1024, "the titles alone are {reply} bytes");

        let (status, html) = get(app, &big.host, "", "/groups").await;
        assert_eq!(status, StatusCode::OK, "the directory");
        let listed = titles
            .iter()
            .flatten()
            .filter(|p| html.contains(p.as_str()))
            .count();
        assert_eq!(listed, 3 * PER_TYPE, "every group is listed");

        let (status, html) = get(app, &big.host, "", &format!("/groups?type={}", names[1])).await;
        assert_eq!(status, StatusCode::OK, "the directory of one type");
        for (t, of_type) in titles.iter().enumerate() {
            let listed = of_type.iter().filter(|p| html.contains(p.as_str())).count();
            let want = if t == 1 { PER_TYPE } else { 0 };
            assert_eq!(listed, want, "type {t}'s groups on the page of type 1");
        }
    });
}

/// Count statements with the query listener, as in production. The binary's
/// one global subscriber, installed before the shared app is built ([`host_app`]).
fn count_statements() {
    use tracing_subscriber::layer::SubscriberExt;
    static SUBSCRIBER: std::sync::Once = std::sync::Once::new();
    SUBSCRIBER.call_once(|| {
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry()
                .with(trovato_kernel::telemetry::query_listener::query_listener()),
        )
        .expect("the only subscriber in this binary");
    });
}

/// One host's measure: the fewest statements of its warm `/groups`
/// requests, those statements, and the page that request answered.
struct Measured {
    queries: u32,
    statements: Vec<String>,
    html: String,
}

/// Warm `/groups` requests on each of `hosts`, interleaved: the fewest
/// statements each host's ran, and its page. Another test's write (a new
/// site, a saved group type: the other lane of the flake gate makes them all
/// the time) retires a cache that the next request on either host reads
/// again, so a few of the requests count more than the page costs; the
/// fewest of ten each is what the page costs.
async fn directory_statements<const N: usize>(app: &TestApp, hosts: [&str; N]) -> [Measured; N] {
    const SAMPLES: usize = 10;
    let mut out: [Measured; N] = std::array::from_fn(|_| Measured {
        queries: u32::MAX,
        statements: Vec::new(),
        html: String::new(),
    });
    for host in hosts {
        let (status, html, _, _) = get_counted(app, host, "", "/groups").await;
        assert_eq!(status, StatusCode::OK, "{html}");
    }
    for _ in 0..SAMPLES {
        for (host, slot) in hosts.iter().zip(out.iter_mut()) {
            let (status, html, queries, statements) = get_counted(app, host, "", "/groups").await;
            assert_eq!(status, StatusCode::OK, "{html}");
            if queries < slot.queries {
                slot.queries = queries;
                slot.statements = statements;
                slot.html = html;
            }
        }
    }
    out
}

/// The directory costs the same statements for one group of a type as for
/// fifty: its access decision and its counts are read once a type, never
/// once a group. (Each type the site sees costs its candidate list, so the
/// comparison sets that statement aside: other tests save network types.)
#[test]
fn the_directory_costs_the_same_statements_for_one_group_as_for_fifty() {
    count_statements();
    run_test(async {
        let app = host_app();
        let sfx = suffix();
        let doc = doc_type(app).await;
        let one = site(app, "one").await;
        let many = site(app, "many").await;
        let name = format!("bg118q{sfx}");
        for s in [&one, &many] {
            on(
                s.id,
                app.state.groups().save_type(&group_type(
                    &name,
                    "Counted clubs",
                    GroupVisibility::Public,
                    &doc,
                )),
            )
            .await
            .expect("the site's type");
        }
        let first = group(app, one.id, &name, &format!("Counted {sfx} 00")).await;
        items_in(app, one.id, first, &doc, &format!("Counted doc {sfx}"), 1).await;
        for i in 0..50 {
            let g = group(app, many.id, &name, &format!("Counted {sfx} {i:02}")).await;
            if i == 0 {
                items_in(app, many.id, g, &doc, &format!("Counted many doc {sfx}"), 1).await;
            }
        }

        let [one_m, many_m] =
            directory_statements(app, [one.host.as_str(), many.host.as_str()]).await;
        let (one_count, one_html) = (one_m.queries, &one_m.html);
        let (many_count, many_html) = (many_m.queries, &many_m.html);
        assert_eq!(
            row_counts(one_html, &format!("Counted {sfx} 00")),
            Some((0, 1)),
            "one group listed: {one_html}"
        );
        let listed = (0..50)
            .filter(|i| many_html.contains(&format!("Counted {sfx} {i:02}<")))
            .count();
        assert_eq!(listed, 50, "fifty groups listed: {many_html}");
        println!("directory statements: one group {one_count}, fifty groups {many_count}");
        assert!(one_count > 0, "the statements were counted");
        // Every group type the site sees costs its one candidate list, with
        // groups or without, and a site made while another test's type is the
        // main site's has a copy of it. Those lists aside, the two pages run the same statements: the access decision,
        // the counts and the page's own, once each whatever the groups.
        let per_group = |statements: &[String]| {
            let mut rest: Vec<String> = statements
                .iter()
                .filter(|s| !s.contains(TYPE_CANDIDATES))
                .cloned()
                .collect();
            rest.sort();
            rest
        };
        let lists = |statements: &[String]| {
            statements
                .iter()
                .filter(|s| s.contains(TYPE_CANDIDATES))
                .count()
        };
        // Exactly one candidate list a type the page names, never one a group.
        let types_named = |html: &str| html.matches("<li><a href=\"/groups?type=").count();
        for m in [&one_m, &many_m] {
            assert!(
                types_named(&m.html) >= 1,
                "the site's type is named: {}",
                m.html
            );
            assert_eq!(
                lists(&m.statements),
                types_named(&m.html),
                "one candidate list a type: {:#?}\n{}",
                m.statements,
                m.html
            );
        }
        assert_eq!(
            per_group(&one_m.statements),
            per_group(&many_m.statements),
            "statements for one group, for fifty:\n{:#?}\n{:#?}",
            one_m.statements,
            many_m.statements
        );
    });
}

/// The normalised statement that lists one group type's candidate groups.
const TYPE_CANDIDATES: &str = "from item where ?=? and type = $? and status = $?";
