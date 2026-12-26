#![allow(clippy::unwrap_used, clippy::expect_used)]
//! An item gather's page on a site where no plugin votes on item access
//! (B507), or where plugins vote and the reader is an anonymous visitor their
//! votes cannot matter to (B636a): one count and one page query, the rows and
//! the total being exactly filter then paginate over
//! `ItemService::check_access`.
//!
//! A vote matters to an anonymous visitor who does not hold `access content`,
//! and to one a draft may be open to, by a wider role grant or by a group
//! role: they keep the access scan, and the plugins decide each draft.
//!
//! The agreement test was written before the counted page and passes on the
//! access scan too: the two paths answer alike, which is what lets the scan
//! be skipped. Its site is generated from [`SEED`], so a failure reproduces.
//!
//! The apps here load no plugin, or one that implements `tap_item_access`,
//! each from a directory of its own.
//!
//! Requires Postgres and Redis; runs in CI.

mod common;

use common::{TestApp, defer_cleanup, run_test};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};
use serde_json::json;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, OnceLock};
use trovato_kernel::gather::{GatherResult, QueryContext, QueryDefinition, QueryDisplay};
use trovato_kernel::group::{
    GroupContentType, GroupRole, GroupType, GroupVisibility, MemberState, RoleScope,
};
use trovato_kernel::models::item_type::CreateItemType;
use trovato_kernel::models::stage::LIVE_STAGE_ID;
use trovato_kernel::models::{Item, ItemType};
use trovato_kernel::tap::UserContext;
use trovato_kernel::telemetry::{RequestProfile, profile};
use uuid::Uuid;

const SEED: u64 = 507;
/// Items the agreement test generates: fewer than the scan's 1,000
/// candidates, so the scan path answers exactly as well.
const ITEMS: usize = 240;
/// Gathers it reads, each as one viewer over several pages.
const CASES: usize = 300;
/// Items and gathers of a site where a plugin votes: fewer, since most are read
/// as the eight anonymous viewers, and each access check may ask the plugin.
const VOTED_ITEMS: usize = 120;
const VOTED_CASES: usize = 80;

/// How many pages an agreement test reads at once.
const READERS: usize = 4;
/// Connections of an app read so: a read holds one and may ask for another, and
/// the tests beside it read too.
const POOL: u32 = 12;

/// The listing of the walks: KernelTrap's `/latest` had this many rows.
const LONG: i32 = 3_569;

/// The types the `test_item_access_facts` fixture votes on: the explicit
/// unpublished grant, a plain Grant, and a Deny, each for everyone.
const OPENED_TYPE: &str = "test_b411_unpub";
const PLAIN_GRANT_TYPE: &str = "test_b411_plain";
const DENIED_TYPE: &str = "test_b411_deny";
const VOTED_TYPES: [&str; 3] = [OPENED_TYPE, PLAIN_GRANT_TYPE, DENIED_TYPE];

/// The type whose drafts the `test_item_grant` fixture shows to everyone.
const GRANTED_TYPE: &str = "test_grant_view";

// ---------------------------------------------------------------------------
// Apps
// ---------------------------------------------------------------------------

/// Record every statement run under a profile. The binary's one subscriber,
/// installed before any app is built.
fn listen_to_statements() {
    static SUBSCRIBER: std::sync::Once = std::sync::Once::new();
    SUBSCRIBER.call_once(|| {
        use tracing_subscriber::layer::SubscriberExt;
        tracing::subscriber::set_global_default(
            tracing_subscriber::registry()
                .with(trovato_kernel::telemetry::query_listener::query_listener()),
        )
        .expect("this file installs the only subscriber");
    });
}

fn app_once(
    cell: &'static OnceLock<TestApp>,
    build: impl std::future::Future<Output = TestApp> + Send + 'static,
) -> &'static TestApp {
    listen_to_statements();
    cell.get_or_init(|| {
        let handle = common::shared_runtime_handle();
        std::thread::spawn(move || handle.block_on(build))
            .join()
            .expect("app init thread panicked")
    })
}

/// An app that loads no plugin at all.
fn plain_app() -> &'static TestApp {
    static APP: OnceLock<TestApp> = OnceLock::new();
    app_once(&APP, async {
        let empty = tempfile::tempdir().expect("an empty plugins directory");
        let dir = empty.path().to_path_buf();
        TestApp::with_config(move |config| {
            config.plugins_dirs = vec![dir];
            config.database_max_connections = POOL;
            common::without_jit(config);
        })
        .await
    })
}

/// An app whose one plugin votes on item access, on types of its own only.
async fn voting_app() -> &'static TestApp {
    listen_to_statements();
    common::scanning_app().await
}

/// The plugin that answers every way there is: it grants the drafts of
/// [`OPENED_TYPE`], plainly grants [`PLAIN_GRANT_TYPE`], denies
/// [`DENIED_TYPE`], and is neutral about any other type.
const DECIDER: &str = "test_item_access_facts";

/// An app whose one plugin is [`DECIDER`], on the database every test shares.
fn deciding_app() -> &'static TestApp {
    static APP: OnceLock<TestApp> = OnceLock::new();
    app_once(&APP, async {
        let dir = common::plugin_copy::copy_with_manifest(DECIDER, str::to_string);
        let plugins = dir.clone();
        let app = common::boot_with_plugins_enabled(&[DECIDER], move |config| {
            config.plugins_dirs = vec![plugins];
            common::without_jit(config);
        })
        .await;
        std::fs::remove_dir_all(&dir).ok();
        make_decided_types(&app).await;
        app
    })
}

/// An app whose one plugin is `plugin`, on a database of its own. Group types
/// reach how every listing that may hold grouped content is read, and here no
/// neighbour saves one, nor has a listing that one saved here would reach.
async fn site_with(plugin: &str, label: &str) -> &'static TestApp {
    listen_to_statements();
    let db = common::migrated_db::migrated_scratch_db(label).await;
    trovato_kernel::plugin::status::install_plugin(db.pool(), plugin, "1.0.0")
        .await
        .expect("enable the plugin");
    let url = db.url();
    db.keep_until_exit().await;
    let dir = common::plugin_copy::copy_with_manifest(plugin, str::to_string);
    let plugins = dir.clone();
    let app = Box::pin(TestApp::with_config(move |config| {
        config.database_url = url;
        config.plugins_dirs = vec![plugins];
        config.database_max_connections = POOL;
        common::without_jit(config);
    }))
    .await;
    std::fs::remove_dir_all(&dir).ok();
    assert!(
        app.state.tap_registry().has_tap("tap_item_access"),
        "build the plugins first: ./scripts/ci-build-plugins.sh"
    );
    // For the life of the process, as the apps the tests share are.
    Box::leak(Box::new(app))
}

/// [`site_with`] the plugin that answers every way there is, and its types.
async fn deciding_site(label: &str) -> &'static TestApp {
    let app = site_with(DECIDER, label).await;
    make_decided_types(app).await;
    app
}

/// Make the types [`DECIDER`] votes on. On the shared database they are left
/// in place: a neighbour may be using them.
async fn make_decided_types(app: &TestApp) {
    assert!(
        app.state.tap_registry().has_tap("tap_item_access"),
        "build the plugins first: ./scripts/ci-build-plugins.sh"
    );
    for decided in VOTED_TYPES {
        app.state
            .content_types()
            .replace(
                decided,
                decided,
                Some("A B411 access fixture type"),
                json!({ "fields": [], "title_label": "Title" }),
            )
            .await
            .expect("a type the plugin votes on");
    }
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

/// Whether the site has a group type that opens drafts to the anonymous. One
/// such type decides how every listing that may hold grouped content is read,
/// not its own content's alone, so a test that makes one holds this alone, and
/// a test of a visitor nothing opens a draft to holds it shared.
static OPEN_GROUPS: common::SiteLock = common::SiteLock::new("group_type:opens_drafts");

/// Read the group types as they are now: another process on this database may
/// have changed them since this one read them.
async fn reload_groups(app: &TestApp) {
    app.state
        .items()
        .group_rules()
        .reload()
        .await
        .expect("reload the group types");
}

fn suffix() -> String {
    Uuid::now_v7().simple().to_string()[20..].to_string()
}

/// Remove everything on the types named `b507%<sfx>`, with the users and
/// stages whose names end the same way.
fn clean_up_after(app: &TestApp, sfx: &str) {
    let db = app.db.clone();
    let groups = app.state.groups().clone();
    let like = format!("b507%{sfx}");
    defer_cleanup(move || async move {
        let group_types: Vec<String> =
            sqlx::query_scalar("SELECT machine_name FROM group_type WHERE machine_name LIKE $1")
                .bind(&like)
                .fetch_all(&db)
                .await
                .expect("the group types");
        for t in group_types {
            groups.delete_type(&t).await.expect("delete a group type");
        }
        for sql in [
            "DELETE FROM group_relationship WHERE group_id IN \
             (SELECT id FROM item WHERE type LIKE $1)",
            "DELETE FROM group_stats WHERE group_id IN (SELECT id FROM item WHERE type LIKE $1)",
            "DELETE FROM item WHERE type LIKE $1",
            "DELETE FROM item_type WHERE type LIKE $1",
            "DELETE FROM stage_config WHERE machine_name LIKE $1",
            "DELETE FROM category_tag WHERE category_id = 'stages' AND label LIKE $1",
            "DELETE FROM users WHERE name LIKE $1",
        ] {
            sqlx::query(sql)
                .bind(&like)
                .execute(&db)
                .await
                .unwrap_or_else(|e| panic!("{sql}: {e}"));
        }
    });
}

/// Remove every item whose title starts with `marker`.
fn remove_titled(app: &TestApp, marker: &str) {
    let (db, like) = (app.db.clone(), format!("{marker} %"));
    defer_cleanup(move || async move {
        sqlx::query("DELETE FROM item WHERE title LIKE $1")
            .bind(&like)
            .execute(&db)
            .await
            .expect("remove the items");
    });
}

/// Save a public group type of `content` whose role opens its groups' drafts
/// to the anonymous visitor. On the shared database the caller holds
/// [`OPEN_GROUPS`] alone.
async fn make_open_group_type(app: &TestApp, name: &str, content: &[&str]) {
    let mut group = GroupType::new(name, "B507 open group", GroupVisibility::Public);
    group.content_types = content
        .iter()
        .map(|t| GroupContentType {
            item_type: t.to_string(),
            cardinality: 1,
        })
        .collect();
    group.roles = vec![role(
        "visitor",
        RoleScope::Outsider,
        &["anonymous"],
        &["view group", "view content", "view unpublished content"],
    )];
    let groups = app.state.groups();
    groups.save_type(&group).await.expect("save the group type");
}

async fn make_type(app: &TestApp, name: &str, kind: &str) {
    make_type_with(app, name, kind, json!([])).await;
}

async fn make_type_with(app: &TestApp, name: &str, kind: &str, fields: serde_json::Value) {
    ItemType::create(
        &app.db,
        CreateItemType {
            type_name: name.to_string(),
            label: name.to_string(),
            description: None,
            has_title: Some(true),
            title_label: Some("Title".to_string()),
            plugin: "core".to_string(),
            settings: Some(json!({ "fields": fields })),
            kind: kind.to_string(),
        },
    )
    .await
    .expect("create the type");
}

async fn make_stage(app: &TestApp, name: &str, visibility: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query(
        "INSERT INTO category_tag (id, category_id, label, weight, created, changed) \
         VALUES ($1, 'stages', $2, 0, 1, 1)",
    )
    .bind(id)
    .bind(name)
    .execute(&app.db)
    .await
    .expect("insert the stage");
    sqlx::query(
        "INSERT INTO stage_config (tag_id, machine_name, visibility, is_default) \
         VALUES ($1, $2, $3, false)",
    )
    .bind(id)
    .bind(name)
    .bind(visibility)
    .execute(&app.db)
    .await
    .expect("configure the stage");
    id
}

async fn make_user(app: &TestApp, name: &str) -> Uuid {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO users (id, name, pass, mail) VALUES ($1, $2, '', $3)")
        .bind(id)
        .bind(name)
        .bind(format!("{name}@example.invalid"))
        .execute(&app.db)
        .await
        .expect("insert a user");
    id
}

fn role(name: &str, scope: RoleScope, site_roles: &[&str], permissions: &[&str]) -> GroupRole {
    let owned = |all: &[&str]| all.iter().map(|s| s.to_string()).collect();
    GroupRole {
        name: name.to_string(),
        label: name.to_string(),
        scope,
        site_roles: owned(site_roles),
        admin: false,
        permissions: owned(permissions),
    }
}

fn anonymous(permissions: &[&str]) -> UserContext {
    let mut viewer = UserContext::anonymous();
    viewer.permissions = permissions.iter().map(|s| s.to_string()).collect();
    viewer
}

async fn read(
    app: &TestApp,
    definition: &QueryDefinition,
    per_page: u32,
    page: u32,
    stages: &[Uuid],
    context: &QueryContext,
) -> GatherResult {
    app.state
        .gather()
        .execute_definition_with_stages(
            definition,
            &QueryDisplay {
                items_per_page: Some(per_page),
                ..Default::default()
            },
            page,
            HashMap::new(),
            stages,
            context,
        )
        .await
        .expect("the gather runs")
}

fn as_viewer(viewer: UserContext) -> QueryContext {
    QueryContext {
        current_user_id: viewer.authenticated.then_some(viewer.id),
        viewer: Some(viewer),
        ..Default::default()
    }
}

fn ids(result: &GatherResult) -> Vec<Uuid> {
    result
        .items
        .iter()
        .map(|row| row["id"].as_str().expect("an id").parse().expect("a uuid"))
        .collect()
}

// ---------------------------------------------------------------------------
// Agreement
// ---------------------------------------------------------------------------

struct Viewer {
    name: &'static str,
    ctx: UserContext,
    stages: Vec<Uuid>,
    /// An anonymous viewer whose role grants more than the published items.
    wide: bool,
}

/// What a generated site has beside its own types.
#[derive(Clone, Copy, PartialEq)]
enum Extra {
    /// Nothing, for an app with no plugin.
    Nothing,
    /// Items of the types [`deciding_app`]'s plugin votes on.
    Votes,
    /// Those, and a group type that opens its drafts to the anonymous.
    VotesAndOpenGroup,
}

/// The generated site: the items of a gather, its viewers, and the types it
/// can name.
struct Site {
    marker: String,
    /// Two content types and a comment type, then the types a plugin votes on.
    types: Vec<String>,
    items: Vec<Item>,
    viewers: Vec<Viewer>,
    internal: Uuid,
    extra: Extra,
}

impl Site {
    /// Whether a listing of `of_type` (`None` for every type) shows `viewer`
    /// published items alone, whatever a plugin votes about a draft.
    ///
    /// A group role that opens drafts counts for a listing of any type a
    /// group may hold, so of all but the comments, and of every type.
    fn published_only(&self, viewer: &Viewer, of_type: Option<&String>) -> bool {
        let group_opens = self.extra == Extra::VotesAndOpenGroup && of_type != Some(&self.types[2]);
        !viewer.ctx.authenticated && !viewer.wide && !group_opens
    }
}

/// Two content types and a comment type; published items and drafts by six
/// authors and by no one, on Live, an Accessible and an Internal stage, in no
/// group, a public or a private one, in two languages, few distinct dates;
/// and what `extra` adds.
async fn generate(app: &TestApp, rng: &mut StdRng, extra: Extra) -> Site {
    let sfx = suffix();
    clean_up_after(app, &sfx);
    common::ensure_translation_table(app);
    let name = |what: &str| format!("b507{what}{sfx}");
    let (a, b, comment) = (name("a"), name("b"), name("k"));
    make_type(app, &a, "content").await;
    make_type(app, &b, "content").await;
    make_type(app, &comment, "comment").await;
    let mut types = vec![a.clone(), b.clone(), comment.clone()];
    if extra != Extra::Nothing {
        types.extend(VOTED_TYPES.map(String::from));
    }
    let accessible = make_stage(app, &name("acc"), "accessible").await;
    let internal = make_stage(app, &name("int"), "internal").await;

    let groups = app.state.groups();
    let (public_t, private_t) = (name("p"), name("q"));
    for (t, visibility) in [
        (&public_t, GroupVisibility::Public),
        (&private_t, GroupVisibility::Private),
    ] {
        let mut group = GroupType::new(t, "B507 group", visibility);
        group.content_types = types
            .iter()
            .filter(|t| **t != comment)
            .map(|t| GroupContentType {
                item_type: t.clone(),
                cardinality: 1,
            })
            .collect();
        group.roles = vec![
            role(
                "visitor",
                RoleScope::Outsider,
                &["anonymous", "authenticated"],
                &["view group", "view content"],
            ),
            role(
                "member",
                RoleScope::Insider,
                &["authenticated"],
                &["view group", "view content", "view own unpublished content"],
            ),
            role(
                "editor",
                RoleScope::Individual,
                &[],
                &["view unpublished content", "view unpublished group"],
            ),
        ];
        groups.save_type(&group).await.expect("save the group type");
    }
    let mut group_types = vec![&public_t, &private_t];
    let open_t = name("o");
    if extra == Extra::VotesAndOpenGroup {
        let content: Vec<&str> = types
            .iter()
            .filter(|t| **t != comment)
            .map(String::as_str)
            .collect();
        make_open_group_type(app, &open_t, &content).await;
        group_types.push(&open_t);
    }
    reload_groups(app).await;
    let creator = UserContext::administrator(make_user(app, &name("creator")).await, vec![]);
    let mut group_ids = Vec::new();
    for t in group_types {
        group_ids.push(
            groups
                .create_group(t, &format!("{sfx} group"), 1, &creator)
                .await
                .expect("create the group")
                .id,
        );
    }

    let live = vec![LIVE_STAGE_ID];
    let staged = |stage: Uuid| vec![stage, LIVE_STAGE_ID];
    let any_a = format!("view any {a}");
    let old_a = format!("view {a} content");
    let own_b = format!("view own {b}");
    let content = "access content";
    let drafts = "view own unpublished content";
    // Name, permissions, stages, and whether they open more than the
    // published items.
    let visitors: [(&'static str, Vec<&str>, Vec<Uuid>, bool); 8] = [
        ("anonymous", vec![content], live.clone(), false),
        (
            "anonymous without access content",
            vec![],
            live.clone(),
            false,
        ),
        (
            "anonymous with a type grant",
            vec![content, &old_a],
            live.clone(),
            true,
        ),
        (
            "anonymous that views any content",
            vec![content, "view any content"],
            live.clone(),
            true,
        ),
        (
            "anonymous with a type grant alone",
            vec![&any_a],
            live.clone(),
            true,
        ),
        (
            "anonymous past the group rules",
            vec![content, "bypass group access"],
            live.clone(),
            false,
        ),
        (
            "anonymous on the Accessible stage",
            vec![content],
            staged(accessible),
            false,
        ),
        (
            "anonymous reading the Internal stage",
            vec![content],
            staged(internal),
            false,
        ),
    ];
    let mut viewers: Vec<Viewer> = visitors
        .into_iter()
        .map(|(name, permissions, stages, wide)| Viewer {
            name,
            ctx: anonymous(&permissions),
            stages,
            wide,
        })
        .collect();
    // Name, permissions, stages, and the standing in both groups.
    let signed_in: Vec<(&'static str, Vec<&str>, Vec<Uuid>, Option<&str>)> = vec![
        ("signed in", vec![content], live.clone(), None),
        ("without access content", vec![], live.clone(), None),
        (
            "author of drafts",
            vec![content, drafts],
            live.clone(),
            None,
        ),
        (
            "author",
            vec![content, "view own content"],
            live.clone(),
            None,
        ),
        (
            "author of a type",
            vec![content, &own_b],
            live.clone(),
            None,
        ),
        (
            "editor",
            vec![content, "view any content"],
            live.clone(),
            None,
        ),
        (
            "editor of a type",
            vec![content, &any_a],
            live.clone(),
            None,
        ),
        ("member", vec![content], live.clone(), Some("")),
        ("group editor", vec![content], live.clone(), Some("editor")),
        (
            "group bypass",
            vec![content, "bypass group access"],
            live.clone(),
            None,
        ),
        (
            "on the Accessible stage",
            vec![content],
            staged(accessible),
            None,
        ),
        (
            "on the Internal stage",
            vec![content],
            staged(internal),
            None,
        ),
        (
            "group editor on the Internal stage",
            vec![content, drafts],
            staged(internal),
            Some("editor"),
        ),
        (
            "naming a stage that does not exist",
            vec![content],
            staged(Uuid::now_v7()),
            None,
        ),
    ];
    // Where a plugin votes the visitors are the point: three signed in readers.
    let signed_in: Vec<_> = signed_in
        .into_iter()
        .filter(|(label, ..)| {
            extra == Extra::Nothing
                || ["author of drafts", "member", "group editor"].contains(label)
        })
        .collect();
    let mut authors = vec![Uuid::nil()];
    for (i, (label, permissions, stages, standing)) in signed_in.into_iter().enumerate() {
        let id = make_user(app, &name(&format!("u{i}"))).await;
        if let Some(role) = standing {
            // The open group type has no role of its own to hold.
            for g in &group_ids[..2] {
                groups
                    .add_member(*g, id, MemberState::Active)
                    .await
                    .expect("join the group");
                if !role.is_empty() {
                    groups
                        .set_individual_roles(*g, id, &[role.to_string()])
                        .await
                        .expect("give the group role");
                }
            }
        }
        authors.push(id);
        let permissions = permissions.iter().map(|s| s.to_string()).collect();
        viewers.push(Viewer {
            name: label,
            ctx: UserContext::authenticated(id, permissions)
                .with_roles(vec!["authenticated".to_string()]),
            stages,
            wide: false,
        });
    }
    viewers.push(Viewer {
        name: "administrator",
        ctx: creator,
        stages: staged(internal),
        wide: false,
    });

    let marker = format!("agree{sfx}");
    remove_titled(app, &marker);
    let mut made = Vec::new();
    let count = if extra == Extra::Nothing {
        ITEMS
    } else {
        VOTED_ITEMS
    };
    for n in 0..count {
        let id = Uuid::now_v7();
        let voted = extra != Extra::Nothing && rng.gen_bool(0.5);
        let item_type = match rng.gen_range(0..10) {
            n if voted => &types[3 + n % VOTED_TYPES.len()],
            0..=4 => &a,
            5..=8 => &b,
            _ => &comment,
        };
        let stage = match rng.gen_range(0..10) {
            0..=6 => LIVE_STAGE_ID,
            7 => accessible,
            _ => internal,
        };
        let status = i16::from(rng.gen_bool(0.6));
        let when = 1_000 + rng.gen_range(0..40_i64);
        let author = authors[rng.gen_range(0..authors.len())];
        let language = if rng.gen_bool(0.3) { "it" } else { "en" };
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, stage_id, language, \
                               created, changed, fields) \
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, '{\"field_city\": \"Barga\"}')",
        )
        .bind(id)
        .bind(item_type)
        .bind(format!("{marker} {n}"))
        .bind(author)
        .bind(status)
        .bind(stage)
        .bind(language)
        .bind(when)
        .bind(2_000 - when)
        .execute(&app.db)
        .await
        .expect("insert an item");
        if rng.gen_bool(0.2) {
            sqlx::query(
                "INSERT INTO item_translation (item_id, language, title, fields) \
                 VALUES ($1, 'it', 'tradotto', '{}')",
            )
            .bind(id)
            .execute(&app.db)
            .await
            .expect("translate an item");
        }
        if *item_type != comment && rng.gen_bool(0.5) {
            groups
                .add_content(group_ids[rng.gen_range(0..group_ids.len())], id)
                .await
                .expect("list the item in a group");
        }
        made.push(id);
    }
    let items = Item::find_by_ids(&app.db, &made).await.expect("the items");
    assert_eq!(items.len(), count);
    Site {
        marker,
        types,
        items,
        viewers,
        internal,
        extra,
    }
}

/// The first page, the last, the one past it and one between, of 300 random
/// gathers as random viewers, hold the rows and report the total that filtering
/// the whole listing with `check_access` and then cutting pages gives.
#[test]
fn a_page_without_an_access_plugin_is_filter_then_paginate() {
    run_test(async {
        Box::pin(pages_agree(plain_app(), Extra::Nothing)).await;
    });
}

/// The same where a plugin votes every way there is: an anonymous visitor's
/// listing is every published item `check_access` allows them, counted and
/// paged by SQL; and one a draft may be open to is shown every item it
/// allows them, drafts included, by the scan. Then the same again once a group
/// role opens drafts to the anonymous, on the one site, which is most of the
/// time this takes.
#[test]
fn a_page_where_a_plugin_votes_is_filter_then_paginate() {
    run_test(async {
        let app = deciding_site("b636a_votes").await;
        Box::pin(pages_agree(app, Extra::Votes)).await;
        Box::pin(pages_agree(app, Extra::VotesAndOpenGroup)).await;
    });
}

/// `run` of each of `jobs`, [`READERS`] at a time, in their order.
async fn at_once<J, T, F, R>(jobs: Vec<J>, run: F) -> Vec<T>
where
    J: Send + 'static,
    T: Send + 'static,
    F: Fn(J) -> R,
    R: Future<Output = T> + Send + 'static,
{
    let gate = Arc::new(tokio::sync::Semaphore::new(READERS));
    let started: Vec<_> = jobs
        .into_iter()
        .map(|job| {
            let (gate, work) = (gate.clone(), run(job));
            tokio::spawn(async move {
                let _turn = gate.acquire_owned().await.expect("the gate is open");
                work.await
            })
        })
        .collect();
    let mut done = Vec::with_capacity(started.len());
    for task in started {
        done.push(task.await.expect("a read"));
    }
    done
}

async fn pages_agree(app: &'static TestApp, extra: Extra) {
    let mut rng = StdRng::seed_from_u64(SEED);
    let site = Box::pin(generate(app, &mut rng, extra)).await;
    let cases = if extra == Extra::Nothing {
        CASES
    } else {
        VOTED_CASES
    };
    let visitors = site.viewers.iter().filter(|v| !v.ctx.authenticated).count();

    let items = Arc::new(site.items.clone());
    let viewers: Vec<_> = site.viewers.iter().map(|v| v.ctx.clone()).collect();
    let allowed: Vec<HashSet<Uuid>> = at_once(viewers, move |viewer| {
        let items = items.clone();
        async move {
            let mut seen = HashSet::new();
            for item in items.iter() {
                let check = app.state.items().check_access(item, "view", &viewer);
                if check.await.expect("the check") {
                    seen.insert(item.id);
                }
            }
            seen
        }
    })
    .await;
    // Agreement about nothing would prove nothing: the viewers differ.
    let distinct: BTreeMap<usize, usize> =
        allowed.iter().fold(BTreeMap::new(), |mut counts, seen| {
            *counts.entry(seen.len()).or_default() += 1;
            counts
        });
    assert!(
        distinct.len() >= if extra == Extra::Nothing { 8 } else { 6 },
        "visible items by viewers: {distinct:?}"
    );

    let (mut reads, mut asked_for) = (Vec::new(), Vec::new());
    let mut wrong = Vec::new();
    // Listings read by an anonymous viewer: counted by SQL, scanned, and
    // scanned with a draft shown.
    let (mut counted, mut scanned, mut with_drafts) = (0, 0, 0);
    for case in 0..cases {
        // Where a plugin votes, three cases in four are an anonymous viewer's.
        let at = if extra != Extra::Nothing && case % 4 != 0 {
            (case - case / 4 - 1) % visitors
        } else {
            case % site.viewers.len()
        };
        let viewer = &site.viewers[at];
        let of_type = (rng.gen_bool(0.7)).then(|| &site.types[rng.gen_range(0..site.types.len())]);
        let kinds: &[&str] = if rng.gen_bool(0.3) {
            &["content", "comment"]
        } else {
            &["content"]
        };
        let status = rng.gen_bool(0.3).then(|| rng.gen_range(0..2_i64));
        let published_only = site.published_only(viewer, of_type);
        let language = rng.gen_bool(0.2).then_some("it");
        let by_created = rng.gen_bool(0.5);
        let newest = rng.gen_bool(0.5);
        let shown_in = rng.gen_bool(0.3).then(|| "it".to_string());
        let per_page = [3, 7, 20, 50, 100][rng.gen_range(0..5)];

        let mut filters = vec![json!(
            { "field": "title", "operator": "contains", "value": site.marker }
        )];
        if let Some(status) = status {
            filters.push(json!({ "field": "status", "operator": "equals", "value": status }));
        }
        if let Some(language) = language {
            filters.push(json!({ "field": "language", "operator": "equals", "value": language }));
        }
        let fields = if rng.gen_bool(0.5) {
            json!([])
        } else {
            json!([{ "field_name": "id" }, { "field_name": "fields.field_city" }])
        };
        let definition: QueryDefinition = serde_json::from_value(json!({
            "base_table": "item",
            "item_type": of_type,
            "kinds": kinds,
            "fields": fields,
            "filters": filters,
            "sorts": [{
                "field": if by_created { "created" } else { "changed" },
                "direction": if newest { "desc" } else { "asc" },
                "nulls": null
            }],
        }))
        .expect("the definition");

        let mut listing: Vec<&Item> = site
            .items
            .iter()
            .filter(|i| of_type.is_none_or(|t| i.item_type == *t))
            .filter(|i| i.item_type != site.types[2] || kinds.len() == 2)
            .filter(|i| status.is_none_or(|s| i64::from(i.status) == s))
            .filter(|i| language.is_none_or(|l| i.language == l))
            .filter(|i| viewer.stages.contains(&i.stage_id))
            .filter(|i| allowed[at].contains(&i.id))
            .filter(|i| i.is_published() || !published_only)
            .collect();
        listing.sort_by_key(|i| (if by_created { i.created } else { i.changed }, i.id));
        if newest {
            listing.reverse();
        }
        let pages = listing.len().div_ceil(per_page).max(1);

        let context = QueryContext {
            language: shown_in,
            ..as_viewer(viewer.ctx.clone())
        };
        let mut asked = vec![1, pages, pages + 1, rng.gen_range(1..=pages)];
        asked.sort_unstable();
        asked.dedup();
        for page in asked {
            reads.push((
                definition.clone(),
                per_page as u32,
                page as u32,
                viewer.stages.clone(),
                context.clone(),
            ));
            asked_for.push((
                case,
                viewer,
                of_type,
                published_only,
                definition.clone(),
                listing.clone(),
                (page, pages, per_page),
            ));
        }
    }
    let results = at_once(
        reads,
        move |(definition, per_page, page, stages, context)| async move {
            let read = profiled(app, &definition, per_page, page, &stages, &context).await;
            (read.0, read.1)
        },
    )
    .await;
    for (asked, (result, inside)) in asked_for.into_iter().zip(results) {
        let (case, viewer, of_type, published_only, definition, listing, at) = asked;
        let (page, pages, per_page) = at;
        // Who is counted by SQL, and who keeps the scan.
        if extra != Extra::Nothing && !viewer.ctx.authenticated {
            let by_sql = published_only
                && !viewer.stages.contains(&site.internal)
                && viewer.ctx.permissions.iter().any(|p| p == "access content");
            assert!(
                reads_by_scan(&inside) != by_sql,
                "case {case}, {}, {of_type:?}: {inside:#?}",
                viewer.name
            );
            if by_sql {
                counted += 1;
            } else {
                scanned += 1;
                with_drafts += usize::from(listing.iter().any(|i| !i.is_published()));
            }
        }
        let want: Vec<Uuid> = listing
            .iter()
            .skip((page - 1) * per_page)
            .take(per_page)
            .map(|i| i.id)
            .collect();
        if ids(&result) != want
            || result.total != listing.len() as u64
            || result.access_capped
            || result.total_is_lower_bound
            || result.has_next != (page < pages)
        {
            wrong.push(format!(
                "case {case}, {}, page {page} of {pages} by {per_page}: {} rows for {}, \
                         total {} for {}; {definition:?}",
                viewer.name,
                result.items.len(),
                want.len(),
                result.total,
                listing.len()
            ));
        }
    }
    // A group that opens drafts leaves the comment listings alone counted.
    let least = if extra == Extra::Votes { 20 } else { 1 };
    assert!(
        extra == Extra::Nothing || (counted >= least && scanned > 20 && with_drafts > 20),
        "{counted} pages counted, {scanned} scanned, {with_drafts} of those with drafts"
    );
    assert!(
        wrong.is_empty(),
        "{} pages of {cases} gathers disagree with check_access (seed {SEED}):\n{}",
        wrong.len(),
        wrong
            .iter()
            .take(10)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    );
}

// ---------------------------------------------------------------------------
// The long listing
// ---------------------------------------------------------------------------

/// [`LONG`] published items of a type of the test's own, one a second, and
/// the listing of them newest first.
async fn long_listing(app: &TestApp) -> (QueryDefinition, Vec<Uuid>) {
    let sfx = suffix();
    clean_up_after(app, &sfx);
    let item_type = format!("b507long{sfx}");
    make_type(app, &item_type, "content").await;
    sqlx::query(
        "INSERT INTO item (id, type, title, author_id, status, created, changed, fields) \
         SELECT gen_random_uuid(), $1, 'long ' || n, $2, 1, n, n, '{}' \
         FROM generate_series(1, $3) n",
    )
    .bind(&item_type)
    .bind(Uuid::nil())
    .bind(LONG)
    .execute(&app.db)
    .await
    .expect("seed the listing");
    let newest_first =
        sqlx::query_scalar("SELECT id FROM item WHERE type = $1 ORDER BY created DESC, id DESC")
            .bind(&item_type)
            .fetch_all(&app.db)
            .await
            .expect("the listing");
    let definition = serde_json::from_value(json!({
        "base_table": "item",
        "item_type": item_type,
        "filters": [{ "field": "status", "operator": "equals", "value": 1 }],
        "sorts": [{ "field": "created", "direction": "desc", "nulls": null }]
    }))
    .expect("the definition");
    (definition, newest_first)
}

/// Follow "next" from page 1 to the end: every row in the order shown, and
/// every result.
async fn walk(
    app: &TestApp,
    definition: &QueryDefinition,
    per_page: u32,
    viewer: UserContext,
) -> (Vec<Uuid>, Vec<GatherResult>) {
    let mut context = as_viewer(viewer);
    let (mut seen, mut pages) = (Vec::new(), Vec::new());
    let mut page = 1;
    loop {
        let result = read(app, definition, per_page, page, &[LIVE_STAGE_ID], &context).await;
        seen.extend(ids(&result));
        let more = result.has_next;
        // A page the scan cut short links to the rest of itself.
        if result.retry_at.is_some() {
            context.page_at.clone_from(&result.retry_at);
        } else {
            page += 1;
            context.page_at = result.page_at.get(&page).cloned();
        }
        pages.push(result);
        if !more {
            return (seen, pages);
        }
        assert!(pages.len() <= LONG as usize, "the pager never ends");
    }
}

/// A page as [`read`] gives it, with what reading it ran: the reads of its
/// transaction, and every statement outside it. As the profile keeps them,
/// lower case and every value a `?`.
async fn profiled(
    app: &TestApp,
    definition: &QueryDefinition,
    per_page: u32,
    page: u32,
    stages: &[Uuid],
    context: &QueryContext,
) -> (GatherResult, Vec<String>, Vec<String>) {
    let request = Arc::new(RequestProfile::new(None, true));
    let result = profile::scope(
        request.clone(),
        read(app, definition, per_page, page, stages, context),
    )
    .await;
    let mut before = request.snapshot().statements;
    let begun = before
        .iter()
        .position(|s| s.starts_with("set local statement_timeout"))
        .expect("the page's transaction");
    let mut inside = before.split_off(begun);
    let ended = inside
        .iter()
        .position(|s| s == "commit")
        .expect("its commit");
    before.extend(inside.split_off(ended + 1));
    (result, inside[1..ended].to_vec(), before)
}

/// Whether a page's transaction read it by the access scan (a scan, then
/// windows) and not by one count.
fn reads_by_scan(inside: &[String]) -> bool {
    let scans = inside
        .iter()
        .any(|s| s.starts_with("select jsonb_build_object"));
    let counts = inside.iter().any(|s| s.starts_with("select count(*)"));
    assert!(scans != counts, "a scan or a count: {inside:#?}");
    scans
}

/// What reading page `page` of 20 from `stages` runs, for `viewer`.
async fn statements(
    app: &TestApp,
    definition: &QueryDefinition,
    page: u32,
    stages: &[Uuid],
    viewer: UserContext,
) -> (Vec<String>, Vec<String>) {
    let context = as_viewer(viewer);
    let (_, inside, outside) = profiled(app, definition, 20, page, stages, &context).await;
    (inside, outside)
}

#[test]
fn a_listing_past_the_scan_cap_pages_to_its_end() {
    run_test(async {
        pages_to_its_end(plain_app(), 20, 179).await;
    });
}

/// The same where a plugin votes: the visitor's listing is counted whole.
#[test]
fn a_visitors_listing_past_the_scan_cap_pages_to_its_end_where_a_plugin_votes() {
    run_test(async {
        pages_to_its_end(voting_app().await, 50, 72).await;
    });
}

async fn pages_to_its_end(app: &TestApp, per_page: u32, last: usize) {
    let (definition, newest_first) = long_listing(app).await;
    let (seen, pages) = walk(app, &definition, per_page, anonymous(&["access content"])).await;
    assert!(
        pages
            .iter()
            .all(|p| p.total == LONG as u64 && !p.total_is_lower_bound),
        "the first page's total is {}",
        pages[0].total
    );
    assert_eq!((pages[0].total_pages as usize, pages.len()), (last, last));
    assert!(seen == newest_first, "every item once, newest first");
}

#[test]
fn a_counted_page_is_one_count_and_one_page_query() {
    run_test(async {
        one_count_and_one_page_query(plain_app()).await;
    });
}

#[test]
fn a_visitors_page_is_one_count_and_one_page_query_where_a_plugin_votes() {
    run_test(async {
        one_count_and_one_page_query(voting_app().await).await;
    });
}

async fn one_count_and_one_page_query(app: &TestApp) {
    let (definition, _) = long_listing(app).await;
    let sfx = suffix();
    clean_up_after(app, &sfx);
    let stage = make_stage(app, &format!("b507count{sfx}"), "accessible").await;
    let live = [LIVE_STAGE_ID];
    let staged = [stage, LIVE_STAGE_ID];
    // Beside the count and the page, a read of another stage looks the
    // stages up, in the snapshot of the rows it decides about.
    for (stages, page, want) in [
        (&live[..], 1, &["select count(*)", "select row_to_json"][..]),
        (&live, 100, &["select count(*)", "select row_to_json"]),
        (&live, 180, &["select count(*)"]),
        (
            &staged,
            1,
            &["select ct.id", "select count(*)", "select row_to_json"],
        ),
    ] {
        let visitor = anonymous(&["access content"]);
        let (inside, outside) = statements(app, &definition, page, stages, visitor).await;
        assert!(
            inside.len() == want.len() && inside.iter().zip(want).all(|(s, w)| s.starts_with(w)),
            "page {page}: {inside:#?}"
        );
        // Around it, each at most once whatever the rows: the type and
        // the author when no cache holds them, and the rows' addresses.
        let mut known = vec!["from item_type ", "from users ", "from url_alias "];
        for s in &outside {
            let at = known.iter().position(|k| s.contains(k));
            known.remove(at.unwrap_or_else(|| panic!("page {page}: {outside:#?}")));
        }
    }
}

/// A page size of nothing shows one row a page, on this path as on the scan.
#[test]
fn a_page_size_of_zero_shows_one_row() {
    run_test(async {
        // The scan is a signed in reader's: a visitor's page is counted.
        let member = UserContext::authenticated(Uuid::now_v7(), vec!["access content".to_string()]);
        for (app, viewer) in [
            (plain_app(), anonymous(&["access content"])),
            (voting_app().await, member),
        ] {
            let context = as_viewer(viewer);
            let (definition, newest_first) = long_listing(app).await;
            let result = read(app, &definition, 0, 1, &[LIVE_STAGE_ID], &context).await;
            assert_eq!(ids(&result), newest_first[..1]);
            assert!(result.has_next, "more rows follow");
        }
    });
}

/// The gather's own field takes the row's `type` key. The item's own type
/// still says which limits apply: the row is shown, as the gather asked for
/// it, without its limited field.
#[test]
fn a_row_that_hides_its_type_never_shows_a_limited_field() {
    run_test(async {
        let app = plain_app();
        let sfx = suffix();
        clean_up_after(app, &sfx);
        let item_type = format!("b507limit{sfx}");
        let salary = json!([{
            "field_name": "salary",
            "field_type": { "Text": { "max_length": null } },
            "label": "Salary",
            "settings": { "access": { "view": true } }
        }]);
        make_type_with(app, &item_type, "content", salary).await;
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields) \
             VALUES (gen_random_uuid(), $1, 'limited', $2, 1, 1, 1, '{\"salary\": \"90000\"}')",
        )
        .bind(&item_type)
        .bind(Uuid::nil())
        .execute(&app.db)
        .await
        .expect("seed the item");
        let listing = |fields: serde_json::Value| -> QueryDefinition {
            serde_json::from_value(json!({
                "base_table": "item", "item_type": item_type, "fields": fields
            }))
            .expect("the definition")
        };
        let context = as_viewer(anonymous(&["access content"]));
        let plain = listing(json!([{ "field_name": "id" }, { "field_name": "fields.salary" }]));
        let result = read(app, &plain, 20, 1, &[LIVE_STAGE_ID], &context).await;
        assert_eq!((result.items.len(), result.total), (1, 1));
        assert!(
            result.items[0].get("salary").is_none(),
            "{:?}",
            result.items
        );

        let hiding = listing(json!([
            { "field_name": "id" },
            { "field_name": "fields.salary" },
            { "field_name": "fields.event_kind", "label": "type" }
        ]));
        let result = read(app, &hiding, 20, 1, &[LIVE_STAGE_ID], &context).await;
        assert_eq!((result.items.len(), result.total), (1, 1));
        let row = result.items[0].as_object().expect("a row");
        assert!(!row.contains_key("salary"), "{row:?}");
        assert!(row.contains_key("type"), "{row:?}");
    });
}

/// Published items and drafts of a type of the test's own and of the type
/// whose drafts the plugin shows, read by a member who may see no draft
/// otherwise.
///
/// The listing names no type, so it is worded by every group type there is,
/// and its page links, bound to that wording, end when one is saved: a
/// database of its own keeps a neighbour from saving one half way.
#[test]
fn a_plugin_that_votes_on_access_keeps_the_scan() {
    run_test(async {
        let app = site_with("test_item_grant", "b507_votes").await;
        let sfx = suffix();
        clean_up_after(app, &sfx);
        let own = format!("b507vote{sfx}");
        make_type(app, &own, "content").await;
        app.state
            .content_types()
            .replace(
                GRANTED_TYPE,
                "Grant view",
                Some("A B378 access fixture type"),
                json!({ "fields": [], "title_label": "Title" }),
            )
            .await
            .expect("the granted type");
        let marker = format!("vote {sfx}");
        let (db, like) = (app.db.clone(), format!("{marker} %"));
        defer_cleanup(move || async move {
            sqlx::query("DELETE FROM item WHERE title LIKE $1")
                .bind(&like)
                .execute(&db)
                .await
                .expect("remove the items");
        });
        sqlx::query(
            "INSERT INTO item (id, type, title, author_id, status, created, changed, fields) \
             SELECT gen_random_uuid(), CASE WHEN n % 2 = 0 THEN $1 ELSE $2 END, \
                    $3 || ' ' || n, $4, CASE WHEN n % 7 = 0 THEN 0 ELSE 1 END, n, n, '{}' \
             FROM generate_series(1, $5) n",
        )
        .bind(&own)
        .bind(GRANTED_TYPE)
        .bind(&marker)
        .bind(Uuid::nil())
        .bind(LONG)
        .execute(&app.db)
        .await
        .expect("seed the listing");
        let definition: QueryDefinition = serde_json::from_value(json!({
            "base_table": "item",
            "filters": [{ "field": "title", "operator": "contains", "value": marker }],
            "sorts": [{ "field": "created", "direction": "desc", "nulls": null }]
        }))
        .expect("the definition");

        let made: Vec<Uuid> =
            sqlx::query_scalar("SELECT id FROM item WHERE title LIKE $1 ORDER BY created DESC")
                .bind(format!("{marker} %"))
                .fetch_all(&app.db)
                .await
                .expect("the listing");
        let items = Item::find_by_ids(&app.db, &made).await.expect("the items");
        let by_id: HashMap<Uuid, &Item> = items.iter().map(|i| (i.id, i)).collect();
        let member = UserContext::authenticated(Uuid::now_v7(), vec!["access content".to_string()]);
        let (mut allowed, mut drafts) = (Vec::new(), 0);
        for id in &made {
            let item = by_id[id];
            let seen = app.state.items().check_access(item, "view", &member);
            if seen.await.expect("the check") {
                drafts += usize::from(item.status == 0);
                allowed.push(*id);
            }
        }
        assert!(
            drafts > 0 && allowed.len() < made.len(),
            "the plugin shows some drafts and leaves others hidden"
        );

        let (inside, _) = statements(app, &definition, 1, &[LIVE_STAGE_ID], member.clone()).await;
        assert!(
            inside[0].starts_with("select jsonb_build_object")
                && !inside.iter().any(|s| s.contains("count(*)")),
            "a scan, then windows: {inside:#?}"
        );
        let (seen, pages) = walk(app, &definition, 20, member).await;
        assert!(pages[0].total_is_lower_bound && pages[0].total < 1_000);
        assert!(
            seen == allowed,
            "every allowed item once, newest first: {} of {}",
            seen.len(),
            allowed.len()
        );
    });
}

// ---------------------------------------------------------------------------
// Which visitors a plugin's vote reaches
// ---------------------------------------------------------------------------

/// One published item and one draft of each type [`deciding_app`]'s plugin
/// votes on, and of a type of the test's own it is neutral about.
struct Voted {
    marker: String,
    /// The type the plugin is neutral about.
    own: String,
    sfx: String,
}

impl Voted {
    async fn new(app: &TestApp) -> Self {
        let sfx = suffix();
        clean_up_after(app, &sfx);
        let own = format!("b507own{sfx}");
        make_type(app, &own, "content").await;
        let voted = Self {
            marker: format!("voted {sfx}"),
            own,
            sfx,
        };
        remove_titled(app, &voted.marker);
        for (vote, item_type) in voted.types() {
            for (what, status) in [("published", 1_i16), ("draft", 0)] {
                sqlx::query(
                    "INSERT INTO item (id, type, title, author_id, status, created, changed, \
                                       fields) \
                     VALUES ($1, $2, $3, $4, $5, 1, 1, '{}')",
                )
                .bind(Uuid::now_v7())
                .bind(item_type)
                .bind(format!("{} {vote} {what}", voted.marker))
                .bind(Uuid::nil())
                .bind(status)
                .execute(&app.db)
                .await
                .expect("insert an item");
            }
        }
        voted
    }

    fn types(&self) -> [(&'static str, &str); 4] {
        [
            ("opened", OPENED_TYPE),
            ("granted", PLAIN_GRANT_TYPE),
            ("denied", DENIED_TYPE),
            ("neutral", &self.own),
        ]
    }

    /// The titles a listing of every type shows `viewer`, without the marker,
    /// sorted; and whether the scan read it.
    async fn listed(&self, app: &TestApp, viewer: &UserContext) -> (Vec<String>, bool) {
        self.listed_in(app, &as_viewer(viewer.clone())).await
    }

    async fn listed_in(&self, app: &TestApp, context: &QueryContext) -> (Vec<String>, bool) {
        let definition: QueryDefinition = serde_json::from_value(json!({
            "base_table": "item",
            "filters": [{ "field": "title", "operator": "contains", "value": self.marker }]
        }))
        .expect("the definition");
        let (result, inside, _) =
            profiled(app, &definition, 20, 1, &[LIVE_STAGE_ID], context).await;
        assert_eq!(result.total, result.items.len() as u64, "the total");
        let mut titles: Vec<String> = result
            .items
            .iter()
            .map(|row| row["title"].as_str().expect("a title"))
            .map(|title| title.replace(&format!("{} ", self.marker), ""))
            .collect();
        titles.sort();
        (titles, reads_by_scan(&inside))
    }

    /// Whether the item check allows `viewer` the draft of [`OPENED_TYPE`].
    async fn opened_draft_allowed(&self, app: &TestApp, viewer: &UserContext) -> bool {
        let id: Uuid = sqlx::query_scalar("SELECT id FROM item WHERE title = $1")
            .bind(format!("{} opened draft", self.marker))
            .fetch_one(&app.db)
            .await
            .expect("the draft's id");
        let items = Item::find_by_ids(&app.db, &[id]).await.expect("the draft");
        app.state
            .items()
            .check_access(&items[0], "view", viewer)
            .await
            .expect("the check")
    }
}

/// The published item of every type, the denied one too: the published fast
/// path decides it before any plugin is asked.
const EVERY_PUBLISHED: [&str; 4] = [
    "denied published",
    "granted published",
    "neutral published",
    "opened published",
];

/// [`EVERY_PUBLISHED`] and `drafts`, sorted.
fn published_and(drafts: &[&str]) -> Vec<String> {
    let mut all: Vec<String> = EVERY_PUBLISHED
        .iter()
        .chain(drafts)
        .map(|t| t.to_string())
        .collect();
    all.sort();
    all
}

/// A visitor who holds `access content` and nothing more: no vote on a draft
/// reaches the listing, though the item's own page opens the one the plugin
/// grants, so the page is counted by SQL.
#[test]
fn a_vote_on_a_draft_changes_nothing_for_the_plain_visitor() {
    run_test(async {
        OPEN_GROUPS.hold_shared().await;
        let app = deciding_app();
        reload_groups(app).await;
        let voted = Voted::new(app).await;
        let viewer = anonymous(&["access content"]);
        assert!(voted.opened_draft_allowed(app, &viewer).await);
        let (titles, scanned) = voted.listed(app, &viewer).await;
        assert_eq!(titles, published_and(&[]));
        assert!(!scanned);
    });
}

/// Without `access content` a visitor sees the published items a plugin
/// grants, so the scan asks it.
#[test]
fn a_visitor_without_access_content_keeps_the_scan() {
    run_test(async {
        OPEN_GROUPS.hold_shared().await;
        let app = deciding_app();
        reload_groups(app).await;
        let voted = Voted::new(app).await;
        let (titles, scanned) = voted.listed(app, &anonymous(&[])).await;
        assert_eq!(titles, ["granted published", "opened published"]);
        assert!(scanned);
    });
}

/// A read that names no viewer holds no permission, and its scan is not
/// narrowed to published items: the plugin is asked about each of them.
#[test]
fn a_read_with_no_viewer_keeps_the_scan() {
    run_test(async {
        let app = deciding_app();
        let voted = Voted::new(app).await;
        let (titles, scanned) = voted.listed_in(app, &QueryContext::default()).await;
        assert_eq!(
            titles,
            ["granted published", "opened draft", "opened published"]
        );
        assert!(scanned);
    });
}

/// A role grant on any type at all opens the visitor's listings to drafts:
/// the scan shows the one the plugin grants and no other.
#[test]
fn a_visitor_with_a_type_grant_keeps_the_scan_and_the_draft_a_plugin_grants() {
    run_test(async {
        let app = deciding_app();
        let voted = Voted::new(app).await;
        let viewer = anonymous(&["access content", "view any something_else"]);
        let (titles, scanned) = voted.listed(app, &viewer).await;
        assert_eq!(titles, published_and(&["opened draft"]));
        assert!(scanned);
    });
}

/// A visitor who may view any content sees every draft but the one a plugin
/// denies: only the scan asks the plugin.
#[test]
fn a_visitor_who_views_any_content_keeps_the_scan_and_never_sees_a_denied_draft() {
    run_test(async {
        let app = deciding_app();
        let voted = Voted::new(app).await;
        let viewer = anonymous(&["access content", "view any content"]);
        let (titles, scanned) = voted.listed(app, &viewer).await;
        assert_eq!(
            titles,
            published_and(&["granted draft", "neutral draft", "opened draft"])
        );
        assert!(scanned);
    });
}

/// A group type that opens its drafts to the anonymous opens a listing that
/// may hold its content to drafts, for a visitor who holds nothing but
/// `access content`: the scan shows the one the plugin grants, in no group.
#[test]
fn a_visitor_a_group_opens_drafts_to_keeps_the_scan_and_the_draft_a_plugin_grants() {
    run_test(async {
        OPEN_GROUPS.hold().await;
        let app = deciding_app();
        let voted = Voted::new(app).await;
        let group_type = format!("b507open{}", voted.sfx);
        make_open_group_type(app, &group_type, &[&voted.own]).await;
        reload_groups(app).await;
        let viewer = anonymous(&["access content"]);
        let (titles, scanned) = voted.listed(app, &viewer).await;
        assert_eq!(titles, published_and(&["opened draft"]));
        assert!(scanned);
    });
}
