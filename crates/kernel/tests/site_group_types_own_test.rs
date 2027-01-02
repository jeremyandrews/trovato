#![allow(clippy::unwrap_used, clippy::expect_used)]
//! Every site has its own group types (hosted tenancy part S10,
//! `docs/design/hosted-tenancy.md`, "What S10 built").
//!
//! A group type is known by its site and its name. A group, its members and its
//! content follow the rules of their own site's type, so a change the main site
//! or another site makes to a type of the same name opens, closes or changes
//! nothing there. The main site's types are templates: a new site gets a copy of
//! each, and `trovato site adopt-template` copies one into an existing site.
//!
//! The tests share one `host` mode app on a scratch database of this file's own
//! with the `trovato_groups` plugin enabled, because they change group types on
//! the main site too. Requires Postgres, Redis and
//! `plugins/trovato_groups/trovato_groups.wasm`.

mod common;

use axum::body::{Body, to_bytes};
use axum::http::{Request, StatusCode, header};
use common::{TestApp, extract_cookies, form_fields, run_test};
use serde_json::{Value, json};
use trovato_kernel::group::{
    GroupContentType, GroupError, GroupRole, GroupType, GroupVisibility, MemberState, RoleScope,
};
use trovato_kernel::middleware::TenantResolution;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::tenant::DEFAULT_TENANT_ID;
use trovato_kernel::models::{CreateItem, Item, User};
use trovato_kernel::services::{site_templates, tenant_service};
use trovato_kernel::tap::UserContext;
use trovato_kernel::tenant_scope::{self, Scope};
use trovato_kernel::tools::{self, Channel, Mode, Principal};
use uuid::Uuid;

const NETWORK_HOST: &str = "network.bg57s10-test.invalid";
const BASE_DOMAIN: &str = "bg57s10-test.invalid";
const PASSWORD: &str = "test-password-123";
const PLUGIN: &str = "trovato_groups";
const TYPES: &str = "/admin/structure/group-types";
const FILE_BODY: &[u8] = b"minutes of a closed meeting";

// ---------------------------------------------------------------------------
// The app, its sites and their people
// ---------------------------------------------------------------------------

static APP: std::sync::OnceLock<TestApp> = std::sync::OnceLock::new();

fn app() -> &'static TestApp {
    APP.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || {
            handle.block_on(async {
                let db = common::migrated_db::migrated_scratch_db("bg57s10_app").await;
                trovato_kernel::plugin::status::install_plugin(db.pool(), PLUGIN, "0.108.0")
                    .await
                    .expect("enable the groups plugin");
                let url = db.url();
                db.drop_at_exit();
                TestApp::for_site(move |config| {
                    config.database_url = url;
                    config.database_max_connections = 10;
                    config.plugins_dirs = vec![common::project_root().join("plugins")];
                    config.runtime.tenant_resolution = TenantResolution::Host;
                    config.runtime.network_host = Some(NETWORK_HOST.to_string());
                    config.runtime.base_domain = Some(BASE_DOMAIN.to_string());
                    config.site_url = format!("https://{NETWORK_HOST}");
                })
                .await
            })
        })
        .join()
        .expect("host mode test app init thread panicked")
    })
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

fn admin() -> UserContext {
    UserContext::administrator(Uuid::nil(), vec!["administer site".to_string()])
}

struct Site {
    host: String,
    tenant: Uuid,
    machine: String,
    owner: Uuid,
}

/// The main site, as [`Site`].
async fn main_site() -> Site {
    open_to_visitors(DEFAULT_TENANT_ID).await;
    Site {
        host: NETWORK_HOST.to_string(),
        tenant: DEFAULT_TENANT_ID,
        machine: "default".to_string(),
        owner: Uuid::nil(),
    }
}

/// Visitors and signed in people of the site `tenant` read and search it.
async fn open_to_visitors(tenant: Uuid) {
    sqlx::query(
        "INSERT INTO role_permissions (role_id, permission) \
         SELECT r.id, p FROM roles r, UNNEST(ARRAY['access content', 'search content']) p \
         WHERE COALESCE(r.tenant_id, $2) = $1 \
           AND r.machine_name IN ('anonymous', 'authenticated') ON CONFLICT DO NOTHING",
    )
    .bind(tenant)
    .bind(DEFAULT_TENANT_ID)
    .execute(&app().db)
    .await
    .expect("open the site");
}

/// A site made through the production service, owned by its own `owner`.
async fn seed_site(label: &str) -> Site {
    let app = app();
    let machine = format!("{label}-{}", suffix());
    let created = tenant_service::create_site_with_new_owner(
        &app.db,
        label,
        &machine,
        "owner",
        &format!("owner-{machine}@{BASE_DOMAIN}"),
        Some(BASE_DOMAIN),
        Some(NETWORK_HOST),
        None,
    )
    .await
    .expect("create site");
    open_to_visitors(created.tenant.id).await;
    reload().await;
    let host = created.primary_domain.expect("a primary domain");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while app.state.tenant_domains().lookup(&host).map(|t| t.id) != Some(created.tenant.id) {
        assert!(std::time::Instant::now() < deadline, "{host} never routed");
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    User::update_password(&app.db, created.owner_id, PASSWORD)
        .await
        .expect("set the owner's password");
    Site {
        host,
        tenant: created.tenant.id,
        machine,
        owner: created.owner_id,
    }
}

/// This server reads the definitions again, as it does on another's bump.
async fn reload() {
    let state = &app().state;
    state.content_types().reload_from_db().await.unwrap();
    state.items().group_rules().reload().await.unwrap();
}

/// Run `work` as a request on `site`'s host would.
async fn on<F: std::future::Future>(site: &Site, work: F) -> F::Output {
    let scope = Scope {
        tenant: site.tenant,
        network_host: site.tenant == DEFAULT_TENANT_ID,
    };
    tenant_scope::scope(scope, Box::pin(work)).await
}

/// A person with an account on `site`, and who they are to the services.
async fn person(site: &Site, tag: &str) -> (Browser, UserContext) {
    let name = format!("s10_{tag}_{}", suffix());
    app()
        .create_test_user(&name, PASSWORD, &format!("{name}@example.com"))
        .await;
    let id = common::user_id_of(app(), &name).await;
    app().put_account_on_tenant(id, site.tenant).await;
    let user = User::find_by_id(&app().db, id).await.unwrap().unwrap();
    let context = on(
        site,
        trovato_kernel::routes::helpers::user_context_for(&app().state, &user),
    )
    .await;
    (Browser::sign_in(site, &name).await, context)
}

// ---------------------------------------------------------------------------
// Group types, groups and what is in them
// ---------------------------------------------------------------------------

/// An item type the main site wrote, which holds a text.
async fn main_item_type(tag: &str) -> String {
    let name = format!("s10{tag}{}", suffix());
    app()
        .state
        .content_types()
        .create(
            &name,
            "Notes",
            None,
            json!({ "fields": [
                { "field_name": "field_text", "field_type": "TextLong", "label": "Text" }
            ] }),
        )
        .await
        .expect("an item type of the main site");
    name
}

fn role(name: &str, scope: RoleScope, site: &[&str], permissions: &[&str]) -> GroupRole {
    GroupRole {
        name: name.into(),
        label: name.into(),
        scope,
        site_roles: site.iter().map(|s| (*s).to_string()).collect(),
        admin: false,
        permissions: permissions.iter().map(|s| (*s).to_string()).collect(),
    }
}

/// A public group type `name` of items of `holds`: anybody sees its groups and
/// what is in them, a member posts, and a manager runs the group.
fn club(name: &str, holds: &str) -> GroupType {
    let mut t = GroupType::new(name, "Clubs", GroupVisibility::Public);
    t.content_types = vec![GroupContentType {
        item_type: holds.to_string(),
        cardinality: 2,
    }];
    let see = ["view group", "view content"];
    t.roles = vec![
        role(
            "visitor",
            RoleScope::Outsider,
            &["anonymous", "authenticated"],
            &see,
        ),
        role(
            "member",
            RoleScope::Insider,
            &["authenticated"],
            &["view group", "view content", "create content"],
        ),
        role(
            "manager",
            RoleScope::Individual,
            &[],
            &["update group", "administer members"],
        ),
    ];
    t
}

/// [`club`] closed to everybody, its members too, and holding nothing.
fn shut(name: &str) -> GroupType {
    GroupType::new(name, "Closed clubs", GroupVisibility::Private)
}

async fn save(site: &Site, t: &GroupType) -> anyhow::Result<()> {
    on(site, app().state.groups().save_type(t)).await
}

async fn type_of(site: &Site, name: &str) -> Option<GroupType> {
    on(site, app().state.groups().get_type(name)).await.unwrap()
}

async fn make(site: &Site, item_type: &str, title: &str, text: &str) -> anyhow::Result<Item> {
    let input = CreateItem {
        item_type: item_type.to_string(),
        title: title.to_string(),
        author_id: site.owner,
        status: Some(1),
        promote: None,
        sticky: None,
        fields: Some(json!({ "field_text": { "value": text } })),
        stage_id: Some(LIVE_STAGE_ID),
        language: Some("en".to_string()),
        log: None,
    };
    on(site, app().state.items().create(input, &admin())).await
}

/// A group on a site, with a member, a manager and a note in it that names a file.
struct Group {
    id: Uuid,
    note: Uuid,
    /// The word of the note's title.
    mark: String,
    /// Where the note's file is.
    file: String,
}

async fn group_on(
    site: &Site,
    type_name: &str,
    holds: &str,
    member: &UserContext,
    manager: &UserContext,
) -> Group {
    let groups = app().state.groups();
    let mark = format!("s10word{}", suffix());
    let id = on(
        site,
        groups.create_group(type_name, &format!("The {mark} club"), 1, &admin()),
    )
    .await
    .unwrap_or_else(|e| panic!("a group of {type_name} on {}: {e:#}", site.machine))
    .id;
    let uploaded = on(
        site,
        app()
            .state
            .files()
            .upload(manager.id, &format!("{mark}.txt"), "text/plain", FILE_BODY),
    )
    .await
    .expect("upload");
    let file = format!("/files/{}", uploaded.uri.strip_prefix("local://").unwrap());
    let note = make(site, holds, &format!("Note {mark}"), &file)
        .await
        .expect("a note")
        .id;
    on(site, async {
        groups.add_content(id, note).await.expect("in the group");
        for person in [member, manager] {
            groups
                .add_member(id, person.id, MemberState::Active)
                .await
                .expect("a member");
        }
        groups
            .set_individual_roles(id, manager.id, &["manager".to_string()])
            .await
            .expect("a manager");
    })
    .await;
    Group {
        id,
        note,
        mark,
        file,
    }
}

/// Where `viewer` is shown the note of `group`: every way a site gives it out.
async fn shown(
    viewer: &Browser,
    site: &Site,
    who: &UserContext,
    group: &Group,
) -> Vec<&'static str> {
    let mut ways = Vec::new();
    let title = format!("Note {}", group.mark);
    for (way, path) in [
        ("page", format!("/item/{}", group.note)),
        ("group page", format!("/group/{}/content", group.id)),
        ("search", format!("/search?q={}", group.mark)),
        ("api", format!("/api/v1/item/{}", group.note)),
        ("api search", format!("/api/v1/search?q={}", group.mark)),
    ] {
        let (status, body) = viewer.get(&path).await;
        if status == StatusCode::OK && body.contains(&title) {
            ways.push(way);
        }
    }
    let listing = format!("s10_list_{}", group.mark);
    let gather = serde_json::from_value(json!({
        "query_id": listing, "label": "Notes", "description": null,
        "definition": { "base_table": "item", "filters": [
            { "field": "title", "operator": "contains", "value": group.mark }] },
        "display": { "items_per_page": 20 }, "plugin": "admin",
    }))
    .unwrap();
    on(site, app().state.gather().register_query(gather))
        .await
        .expect("a listing");
    let (_, body) = viewer.get(&format!("/gather/{listing}")).await;
    if body.contains(&title) {
        ways.push("listing");
    }
    let (status, _) = viewer.get(&group.file).await;
    if status == StatusCode::OK {
        ways.push("file");
    }
    if who.authenticated {
        let answer = on(
            site,
            tools::invoke(
                &app().state,
                &Principal::session(who.id),
                Channel::Form,
                "item_get",
                json!({ "id": group.note }),
                Mode::Execute,
            ),
        )
        .await;
        if answer.is_ok_and(|a| a.into_value().to_string().contains(&title)) {
            ways.push("tool");
        }
    }
    ways
}

const EVERYWHERE: [&str; 7] = [
    "page",
    "group page",
    "search",
    "api",
    "api search",
    "listing",
    "file",
];

fn with_tools() -> Vec<&'static str> {
    let mut ways = EVERYWHERE.to_vec();
    ways.push("tool");
    ways
}

/// Whether `who` may post in `group` and run it.
async fn may(site: &Site, who: &UserContext, group: &Group) -> (bool, bool) {
    on(site, async {
        let groups = app().state.groups();
        (
            groups.can(group.id, who, "create content").await.unwrap(),
            groups
                .can(group.id, who, "administer members")
                .await
                .unwrap(),
        )
    })
    .await
}

// ---------------------------------------------------------------------------
// Somebody at a browser
// ---------------------------------------------------------------------------

struct Browser {
    host: String,
    ip: String,
    cookies: String,
}

impl Browser {
    /// Somebody who is not signed in.
    fn visitor(site: &Site) -> Self {
        Self {
            host: site.host.clone(),
            ip: common::test_ip_for(&Uuid::now_v7().to_string()),
            cookies: String::new(),
        }
    }

    async fn sign_in(site: &Site, name: &str) -> Self {
        let mut browser = Self::visitor(site);
        let response = app()
            .request(
                Request::post("/user/login/json")
                    .header(header::HOST, &browser.host)
                    .header("content-type", "application/json")
                    .header("x-forwarded-for", &browser.ip)
                    .body(Body::from(
                        json!({ "username": name, "password": PASSWORD }).to_string(),
                    ))
                    .unwrap(),
            )
            .await;
        assert_eq!(response.status(), StatusCode::OK, "sign {name} in");
        browser.cookies = extract_cookies(&response);
        browser
    }

    async fn send(
        &self,
        request: axum::http::request::Builder,
        body: String,
    ) -> (StatusCode, String) {
        let response = app()
            .request_with_cookies(
                request
                    .header(header::HOST, &self.host)
                    .header("x-forwarded-for", &self.ip)
                    .header("accept", "text/html")
                    .body(Body::from(body))
                    .unwrap(),
                &self.cookies,
            )
            .await;
        let status = response.status();
        let bytes = to_bytes(response.into_body(), 8 * 1024 * 1024)
            .await
            .unwrap();
        let text = String::from_utf8_lossy(&bytes).replace("&#x2F;", "/");
        (status, text)
    }

    async fn get(&self, path: &str) -> (StatusCode, String) {
        self.send(Request::get(path), String::new()).await
    }

    /// Open `page` and post its form `form` to `action` with `fields`.
    async fn submit(&self, page: &str, form: &str, action: &str, fields: &str) -> StatusCode {
        let (status, html) = self.get(page).await;
        assert_eq!(status, StatusCode::OK, "{} {page}: {html}", self.host);
        let body = format!("{}&{fields}", form_fields(&html, form));
        self.send(
            Request::post(action).header("content-type", "application/x-www-form-urlencoded"),
            body,
        )
        .await
        .0
    }
}

// ---------------------------------------------------------------------------
// One site's change is that site's alone
// ---------------------------------------------------------------------------

/// The main site shuts its type, takes its roles and what it holds away, and then
/// deletes it. On another site a visitor and a member are shown the group's note
/// by every way they were, and the member posts and the manager runs the group as
/// before. On the main site the change holds.
#[test]
fn a_change_by_the_main_site_reaches_no_other_site() {
    run_test(async {
        let main = main_site().await;
        let holds = main_item_type("n").await;
        let name = format!("s10club{}", suffix());
        save(&main, &club(&name, &holds)).await.unwrap();
        let site = seed_site("s10a").await;

        let mut stage = Vec::new();
        for here in [&site, &main] {
            let (member, member_is) = person(here, "member").await;
            let (_, manager_is) = person(here, "manager").await;
            let group = group_on(here, &name, &holds, &member_is, &manager_is).await;
            stage.push((here, member, member_is, manager_is, group));
        }
        for (here, member, member_is, manager_is, group) in &stage {
            let visitor = Browser::visitor(here);
            let nobody = UserContext::anonymous();
            assert_eq!(shown(&visitor, here, &nobody, group).await, EVERYWHERE);
            assert_eq!(shown(member, here, member_is, group).await, with_tools());
            assert_eq!(may(here, member_is, group).await, (true, false));
            assert_eq!(may(here, manager_is, group).await, (true, true));
        }

        // What it holds may only go once nothing of it is in the main site's group.
        let (_, _, member_is, _, mains) = &stage[1];
        let mut closed = club(&name, &holds);
        closed.visibility = GroupVisibility::Private;
        closed.roles.clear();
        save(&main, &closed).await.expect("the main site's change");
        let (member, visitor) = (&stage[1].1, Browser::visitor(&main));
        let nobody = UserContext::anonymous();
        assert!(shown(&visitor, &main, &nobody, mains).await.is_empty());
        assert!(shown(member, &main, member_is, mains).await.is_empty());
        assert_eq!(may(&main, member_is, mains).await, (false, false));
        on(
            &main,
            app().state.groups().remove_content(mains.id, mains.note),
        )
        .await
        .unwrap();
        save(&main, &shut(&name))
            .await
            .expect("no other site's groups keep the main site from it");

        let unchanged = || async {
            let (here, member, member_is, manager_is, group) = &stage[0];
            let visitor = Browser::visitor(here);
            let nobody = UserContext::anonymous();
            assert_eq!(shown(&visitor, here, &nobody, group).await, EVERYWHERE);
            assert_eq!(shown(member, here, member_is, group).await, with_tools());
            assert_eq!(may(here, member_is, group).await, (true, false));
            assert_eq!(may(here, manager_is, group).await, (true, true));
            assert_eq!(type_of(here, &name).await, Some(club(&name, &holds)));
        };
        unchanged().await;

        assert!(
            on(&main, app().state.groups().delete_type(&name))
                .await
                .unwrap()
        );
        unchanged().await;
        let stats: Option<(i32, i32)> = sqlx::query_as(
            "SELECT member_count, content_count FROM group_stats WHERE group_id = $1",
        )
        .bind(stage[0].4.id)
        .fetch_optional(&app().db)
        .await
        .unwrap();
        assert_eq!(stats, Some((2, 1)), "the site's group keeps its counts");
    });
}

/// The owner of a site is shown its copy of the main site's type with its actions,
/// changes it in its form and deletes it, once no group is of it. Neither the main
/// site's type nor another site's copy changes, and no one else may do it.
#[test]
fn a_sites_owner_changes_and_deletes_its_copy() {
    run_test(async {
        let main = main_site().await;
        let holds = main_item_type("c").await;
        let name = format!("s10copy{}", suffix());
        save(&main, &club(&name, &holds)).await.unwrap();
        let (a, b) = (seed_site("s10oa").await, seed_site("s10ob").await);
        let owner = Browser::sign_in(&a, "owner").await;
        let (reader, reader_is) = person(&a, "reader").await;

        let (status, list) = owner.get(TYPES).await;
        assert_eq!(status, StatusCode::OK, "{list}");
        let edit = format!("{TYPES}/{name}");
        let delete = format!("{TYPES}/{name}/delete");
        for link in [&edit, &format!("{edit}/roles"), &delete] {
            assert!(list.contains(&format!("\"{link}\"")), "{link}: {list}");
        }

        let fields = "label=Our+clubs&visibility=private&join_policy=request&max_members=12\
                      &invite_expiry_days=5&save=Save+settings";
        let status = owner
            .submit(&edit, "trovato_groups_type_settings", &edit, fields)
            .await;
        assert!(status.is_redirection() || status.is_success(), "{status}");
        let ours = type_of(&a, &name).await.expect("the site's type");
        assert_eq!(ours.label, "Our clubs");
        assert_eq!(ours.visibility, GroupVisibility::Private);
        assert_eq!(ours.max_members, Some(12));
        assert_eq!(ours.roles, club(&name, &holds).roles);
        for other in [&main, &b] {
            let theirs = type_of(other, &name).await;
            assert_eq!(theirs, Some(club(&name, &holds)), "{}", other.machine);
        }

        // Nobody but the owner.
        for path in [TYPES, &edit, &delete] {
            let (status, _) = reader.get(path).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{path}");
        }

        // A type with a group stays, and so does everything about the group.
        let (_, manager_is) = person(&a, "manager").await;
        let group = group_on(&a, &name, &holds, &reader_is, &manager_is).await;
        let status = owner
            .submit(
                &delete,
                "trovato_groups_type_delete",
                &delete,
                "delete=Delete",
            )
            .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(type_of(&a, &name).await.is_some());
        assert_eq!(may(&a, &manager_is, &group).await, (true, true));

        on(&a, app().state.items().delete(group.id, &admin()))
            .await
            .expect("delete the group");
        let status = owner
            .submit(
                &delete,
                "trovato_groups_type_delete",
                &delete,
                "delete=Delete",
            )
            .await;
        assert!(status.is_redirection() || status.is_success(), "{status}");
        assert_eq!(type_of(&a, &name).await, None);
        for other in [&main, &b] {
            let theirs = type_of(other, &name).await;
            assert_eq!(theirs, Some(club(&name, &holds)), "{}", other.machine);
        }
        let (status, _) = owner.get(&edit).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    });
}

// ---------------------------------------------------------------------------
// A name is one site's
// ---------------------------------------------------------------------------

/// Two sites write a type of one name that the main site has too, each by its own
/// form, and the main site writes one of a name a site has. Each keeps its own. A
/// name the site has already, as a group type or as an item type, is refused.
#[test]
fn each_site_writes_types_of_any_name() {
    run_test(async {
        let main = main_site().await;
        let (a, b) = (seed_site("s10na").await, seed_site("s10nb").await);
        // The main site's comes after the sites, which have no copy of it.
        let holds = main_item_type("w").await;
        let name = format!("s10name{}", suffix());
        save(&main, &club(&name, &holds)).await.unwrap();
        for site in [&a, &b] {
            assert_eq!(type_of(site, &name).await, None, "{}", site.machine);
            let owner = Browser::sign_in(site, "owner").await;
            let fields = format!(
                "machine_name={name}&label={}&add=Add+group+type",
                site.machine
            );
            let add = format!("{TYPES}/add");
            let status = owner
                .submit(TYPES, "trovato_groups_type_add", &add, &fields)
                .await;
            assert!(status.is_redirection() || status.is_success(), "{status}");
            // Again is refused, and changes nothing.
            let again = format!("machine_name={name}&label=Again&add=Add+group+type");
            let status = owner
                .submit(TYPES, "trovato_groups_type_add", &add, &again)
                .await;
            assert_eq!(status, StatusCode::CONFLICT);
        }
        for (site, label) in [(&a, &a.machine), (&b, &b.machine), (&main, &"Clubs".into())] {
            let t = type_of(site, &name).await.expect("its own type");
            assert_eq!(&t.label, label);
        }

        // The other way round: the site's first.
        let first = format!("s10first{}", suffix());
        save(&a, &shut(&first)).await.expect("the site's type");
        save(&main, &club(&first, &holds))
            .await
            .expect("the main site's type of the name");
        assert_eq!(type_of(&a, &first).await, Some(shut(&first)));
        assert_eq!(type_of(&b, &first).await, None);

        // An item type of the site's own is no group type's name.
        let taken = format!("s10taken{}", suffix());
        on(
            &a,
            app()
                .state
                .content_types()
                .create(&taken, "Ours", None, json!({ "fields": [] })),
        )
        .await
        .expect("the site's item type");
        let refused = save(&a, &shut(&taken))
            .await
            .expect_err("the name is taken");
        assert!(
            matches!(
                refused.downcast_ref::<GroupError>(),
                Some(GroupError::ItemTypeTaken(_))
            ),
            "{refused:#}"
        );
        assert_eq!(type_of(&a, &taken).await, None);
    });
}

/// A site without a type of a name cannot make a group of it, whoever has one: not
/// by the service, the form, a tool or an import. Nor does its group take an item
/// of another site's.
#[test]
fn a_site_makes_no_group_of_another_sites_type() {
    run_test(async {
        let main = main_site().await;
        let (a, b) = (seed_site("s10ga").await, seed_site("s10gb").await);
        let holds = main_item_type("g").await;
        let mains = format!("s10mains{}", suffix());
        save(&main, &club(&mains, &holds)).await.unwrap();
        let of_b = format!("s10ofb{}", suffix());
        save(&b, &shut(&of_b)).await.unwrap();
        let owner = Browser::sign_in(&a, "owner").await;
        for name in [&mains, &of_b] {
            let made = on(
                &a,
                app().state.groups().create_group(name, "Ours", 1, &admin()),
            )
            .await
            .expect_err("no such type here");
            assert!(
                matches!(
                    made.downcast_ref::<GroupError>(),
                    Some(GroupError::UnknownType(_))
                ),
                "{made:#}"
            );
            let (status, _) = owner.get(&format!("/item/add/{name}")).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "the form of {name}");
            let by_tool = on(
                &a,
                tools::invoke(
                    &app().state,
                    &Principal::session(a.owner),
                    Channel::Form,
                    "item_create",
                    json!({ "content_type": name, "title": "Ours", "fields": {} }),
                    Mode::Execute,
                ),
            )
            .await;
            assert!(by_tool.is_err(), "a tool made a group of {name}");
            let line = json!({
                "type": "item", "id": Uuid::now_v7(), "item_type": name, "title": "Ours",
                "author_id": a.owner, "created": 1, "changed": 1, "fields": {},
            });
            let imported = on(
                &a,
                trovato_kernel::import::import(&app().state, line.to_string().as_bytes(), false),
            )
            .await;
            assert!(imported.is_err(), "an import made a group of {name}");
        }
        let there: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM item WHERE tenant_id = $1 AND title = 'Ours'")
                .bind(a.tenant)
                .fetch_one(&app().db)
                .await
                .unwrap();
        assert_eq!(there, 0);

        // Another site's note is no content of a group here, nor is what a type
        // of the same name holds elsewhere.
        let own = format!("s10own{}", suffix());
        site_templates::adopt(&app().db, &a.machine, "item_type", &holds, false)
            .await
            .unwrap();
        reload().await;
        save(&a, &shut(&own)).await.unwrap();
        save(&main, &club(&own, &holds)).await.unwrap();
        let group = on(
            &a,
            app()
                .state
                .groups()
                .create_group(&own, "Ours too", 1, &admin()),
        )
        .await
        .unwrap();
        let theirs = make(&main, &holds, "Theirs", "").await.unwrap();
        let ours = make(&a, &holds, "Our note", "").await.unwrap();
        for item in [theirs.id, ours.id] {
            let added = on(&a, app().state.groups().add_content(group.id, item)).await;
            assert!(added.is_err(), "{item} is in the group");
        }
    });
}

// ---------------------------------------------------------------------------
// Templates
// ---------------------------------------------------------------------------

/// The hash of the template the copy of `kind` and `id` on `site` is of.
async fn origin(site: &Site, kind: &str, id: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT template_sha256 FROM template_origin \
         WHERE tenant_id = $1 AND kind = $2 AND template_id = $3",
    )
    .bind(site.tenant)
    .bind(kind)
    .bind(id)
    .fetch_optional(&app().db)
    .await
    .unwrap()
}

/// A new site has a copy of each of the main site's group types, which records
/// where it came from, and makes a group of it at once.
#[test]
fn a_new_site_has_a_copy_of_each_group_type() {
    run_test(async {
        let main = main_site().await;
        let holds = main_item_type("t").await;
        let names = [format!("s10ta{}", suffix()), format!("s10tb{}", suffix())];
        save(&main, &club(&names[0], &holds)).await.unwrap();
        save(&main, &shut(&names[1])).await.unwrap();
        let site = seed_site("s10new").await;
        let owned: Vec<String> = sqlx::query_scalar(
            "SELECT machine_name FROM group_type WHERE tenant_id = $1 ORDER BY 1",
        )
        .bind(site.tenant)
        .fetch_all(&app().db)
        .await
        .unwrap();
        for name in &names {
            assert!(owned.contains(name), "{owned:?}");
            assert!(origin(&site, "group_type", name).await.is_some(), "{name}");
            assert!(origin(&site, "item_type", name).await.is_some(), "{name}");
            assert_eq!(type_of(&site, name).await, type_of(&main, name).await);
            on(
                &site,
                app()
                    .state
                    .groups()
                    .create_group(name, "First", 1, &admin()),
            )
            .await
            .expect("a group at once");
        }
    });
}

/// `adopt-template` gives an existing site a group type of the main site's with the
/// item types it is made of that the site lacks, keeps what the site has, and
/// replaces it when told to.
#[test]
fn adopting_a_group_type_copies_what_it_is_made_of() {
    run_test(async {
        let main = main_site().await;
        let site = seed_site("s10ad").await;
        let holds = main_item_type("a").await;
        let name = format!("s10adopt{}", suffix());
        save(&main, &club(&name, &holds)).await.unwrap();
        assert_eq!(type_of(&site, &name).await, None);

        let adopt = |replace: bool| {
            let (site, name) = (&site, &name);
            async move {
                let done =
                    site_templates::adopt(&app().db, &site.machine, "group_type", name, replace)
                        .await
                        .unwrap_or_else(|e| panic!("adopt {name}: {e:#}"));
                reload().await;
                done
            }
        };
        assert!(matches!(
            adopt(false).await,
            site_templates::Adopted::Copied { .. }
        ));
        assert_eq!(type_of(&site, &name).await, Some(club(&name, &holds)));
        for (kind, id) in [
            ("group_type", &name),
            ("item_type", &name),
            ("item_type", &holds),
        ] {
            assert!(origin(&site, kind, id).await.is_some(), "{kind} {id}");
        }
        let (_, member_is) = person(&site, "member").await;
        let (_, manager_is) = person(&site, "manager").await;
        let group = group_on(&site, &name, &holds, &member_is, &manager_is).await;

        let mut ours = club(&name, &holds);
        ours.label = "Ours".to_string();
        save(&site, &ours).await.unwrap();
        assert_eq!(adopt(false).await, site_templates::Adopted::Unchanged);
        assert_eq!(type_of(&site, &name).await, Some(ours));
        // What the anonymous search index says of its groups follows the rules
        // they have from now on.
        sqlx::query("DELETE FROM search_index_queue WHERE item_id = $1")
            .bind(group.id)
            .execute(&app().db)
            .await
            .unwrap();
        assert!(matches!(
            adopt(true).await,
            site_templates::Adopted::Replaced { .. }
        ));
        assert_eq!(type_of(&site, &name).await, Some(club(&name, &holds)));
        let queued: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM search_index_queue WHERE item_id = $1)",
        )
        .bind(group.id)
        .fetch_one(&app().db)
        .await
        .unwrap();
        assert!(queued, "the search index keeps the group as it was");
        // One whose groups hold what the template no longer does is refused.
        save(&main, &shut(&name)).await.unwrap();
        let refused =
            site_templates::adopt(&app().db, &site.machine, "group_type", &name, true).await;
        assert!(refused.is_err(), "a note lost its group's rules");
    });
}

// ---------------------------------------------------------------------------
// Files of groups
// ---------------------------------------------------------------------------

/// Two sites and the main site with types of one name each export their own groups,
/// one line each, and import them into themselves without a change; a changed file
/// changes the one site.
#[test]
fn group_files_carry_each_sites_own_types() {
    run_test(async {
        let main = main_site().await;
        let holds = main_item_type("f").await;
        let name = format!("s10file{}", suffix());
        save(&main, &club(&name, &holds)).await.unwrap();
        let (a, b) = (seed_site("s10fa").await, seed_site("s10fb").await);
        let mut sites = Vec::new();
        for site in [&a, &b, &main] {
            let mut own = club(&name, &holds);
            own.label = format!("Clubs of {}", site.machine);
            save(site, &own).await.unwrap();
            let (_, member_is) = person(site, "member").await;
            let (_, manager_is) = person(site, "manager").await;
            let group = group_on(site, &name, &holds, &member_is, &manager_is).await;
            // An import gives what the install's anonymous account wrote to one of
            // the site's.
            sqlx::query("UPDATE item SET author_id = $2 WHERE id = $1")
                .bind(group.id)
                .bind(manager_is.id)
                .execute(&app().db)
                .await
                .unwrap();
            sites.push((site, group, own));
        }
        for (site, group, own) in &sites {
            let lines = on(site, trovato_kernel::import::export_groups(&app().db))
                .await
                .unwrap();
            let of_type: Vec<&Value> = lines
                .iter()
                .filter(|l| l["machine_name"] == json!(name))
                .collect();
            assert_eq!(of_type.len(), 1, "{}", site.machine);
            assert_eq!(of_type[0]["label"], json!(own.label));
            let groups: Vec<&Value> = lines
                .iter()
                .filter(|l| l["item_type"] == json!(name))
                .collect();
            assert_eq!(groups.len(), 1, "{}: {groups:?}", site.machine);
            assert_eq!(groups[0]["id"], json!(group.id));

            let import = |lines: Vec<Value>| async move {
                let text: String = lines.iter().map(|l| format!("{l}\n")).collect();
                on(
                    site,
                    trovato_kernel::import::import(&app().state, text.as_bytes(), false),
                )
                .await
                .unwrap_or_else(|e| panic!("import into {}: {e:#}", site.machine))
            };
            let ours: Vec<Value> = lines
                .iter()
                .filter(|l| {
                    l["machine_name"] == json!(name)
                        || l["id"] == json!(group.id)
                        || l["group_id"] == json!(group.id)
                })
                .cloned()
                .collect();
            assert_eq!(import(ours.clone()).await.changes(), 0, "{}", site.machine);
            let mut changed = ours[0].clone();
            changed["label"] = json!(format!("Imported {}", site.machine));
            assert_eq!(import(vec![changed]).await.changes(), 1);
        }
        for (site, ..) in &sites {
            let label = type_of(site, &name).await.unwrap().label;
            assert_eq!(label, format!("Imported {}", site.machine));
        }
    });
}

// ---------------------------------------------------------------------------
// A listing over every site
// ---------------------------------------------------------------------------

/// A network wide listing on the main site shows the notes of the sites whose type
/// says what the main site's does, and leaves out those of a site that changed its
/// own: the listing reads the main site's rules, and a closed group's note is never
/// shown by them.
#[test]
fn a_network_wide_listing_opens_no_group_a_site_closed() {
    run_test(async {
        let main = main_site().await;
        let holds = main_item_type("l").await;
        let name = format!("s10wide{}", suffix());
        save(&main, &club(&name, &holds)).await.unwrap();
        let (a, b) = (seed_site("s10la").await, seed_site("s10lb").await);
        let mut groups = Vec::new();
        for site in [&a, &b] {
            let (_, member_is) = person(site, "member").await;
            let (_, manager_is) = person(site, "manager").await;
            groups.push(group_on(site, &name, &holds, &member_is, &manager_is).await);
        }
        let listing = format!("s10_wide_{}", suffix());
        let gather = serde_json::from_value(json!({
            "query_id": listing, "label": "Every site's notes", "description": null,
            "definition": { "base_table": "item", "network_wide": true, "filters": [
                { "field": "title", "operator": "starts_with", "value": "Note s10word" }] },
            "display": { "items_per_page": 100 }, "plugin": "admin",
        }))
        .unwrap();
        on(&main, app().state.gather().register_query(gather))
            .await
            .unwrap();
        let visitor = Browser::visitor(&main);
        let listed = || async {
            let (status, body) = visitor.get(&format!("/gather/{listing}")).await;
            assert_eq!(status, StatusCode::OK, "{body}");
            groups
                .iter()
                .map(|g| body.contains(&g.mark))
                .collect::<Vec<bool>>()
        };
        assert_eq!(listed().await, [true, true]);
        let mut closed = club(&name, &holds);
        closed.visibility = GroupVisibility::Private;
        save(&a, &closed).await.expect("the site closes its clubs");
        assert_eq!(listed().await, [false, true]);
        // Nor is anything lost or opened by a name alone on the main site.
        let mut renamed = club(&name, &holds);
        renamed.label = "Other words".to_string();
        save(&main, &renamed).await.unwrap();
        assert_eq!(listed().await, [false, true]);
    });
}
