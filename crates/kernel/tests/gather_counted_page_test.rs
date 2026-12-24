#![allow(clippy::unwrap_used, clippy::expect_used)]
//! An item gather's page on a site where no plugin votes on item access
//! (B507): one count and one page query, the rows and the total being exactly
//! filter then paginate over `ItemService::check_access`.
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

/// The listing of the walks: KernelTrap's `/latest` had this many rows.
const LONG: i32 = 3_569;

const VOTING_PLUGIN: &str = "test_item_grant";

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
        TestApp::with_config(move |config| config.plugins_dirs = vec![dir]).await
    })
}

/// An app whose one plugin votes on item access, on types of its own only.
fn voting_app() -> &'static TestApp {
    static APP: OnceLock<TestApp> = OnceLock::new();
    app_once(&APP, async {
        let dir = common::plugin_copy::copy_with_manifest(VOTING_PLUGIN, str::to_string);
        let plugins = dir.clone();
        let app = common::boot_with_plugins_enabled(&[VOTING_PLUGIN], move |config| {
            config.plugins_dirs = vec![plugins];
        })
        .await;
        std::fs::remove_dir_all(&dir).ok();
        app
    })
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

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

async fn make_type(app: &TestApp, name: &str, kind: &str) {
    ItemType::create(
        &app.db,
        CreateItemType {
            type_name: name.to_string(),
            label: name.to_string(),
            description: None,
            has_title: Some(true),
            title_label: Some("Title".to_string()),
            plugin: "core".to_string(),
            settings: Some(json!({ "fields": [] })),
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
}

/// The generated site: the items of a gather, its viewers, and the types it
/// can name.
struct Site {
    marker: String,
    types: Vec<String>,
    items: Vec<Item>,
    viewers: Vec<Viewer>,
}

/// Two content types and a comment type; published items and drafts by six
/// authors and by no one, on Live, an Accessible and an Internal stage, in no
/// group, a public or a private one, in two languages, few distinct dates.
async fn generate(app: &TestApp, rng: &mut StdRng) -> Site {
    let sfx = suffix();
    clean_up_after(app, &sfx);
    common::ensure_translation_table(app);
    let name = |what: &str| format!("b507{what}{sfx}");
    let (a, b, comment) = (name("a"), name("b"), name("k"));
    make_type(app, &a, "content").await;
    make_type(app, &b, "content").await;
    make_type(app, &comment, "comment").await;
    let accessible = make_stage(app, &name("acc"), "accessible").await;
    let internal = make_stage(app, &name("int"), "internal").await;

    let groups = app.state.groups();
    let (public_t, private_t) = (name("p"), name("q"));
    for (t, visibility) in [
        (&public_t, GroupVisibility::Public),
        (&private_t, GroupVisibility::Private),
    ] {
        let mut group = GroupType::new(t, "B507 group", visibility);
        group.content_types = [&a, &b]
            .map(|t| GroupContentType {
                item_type: t.clone(),
                cardinality: 1,
            })
            .to_vec();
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
    app.state
        .items()
        .group_rules()
        .reload()
        .await
        .expect("reload the group types");
    let creator = UserContext::administrator(make_user(app, &name("creator")).await, vec![]);
    let mut group_ids = Vec::new();
    for t in [&public_t, &private_t] {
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
    let mut viewers = vec![
        Viewer {
            name: "anonymous",
            ctx: anonymous(&[content]),
            stages: live.clone(),
        },
        Viewer {
            name: "anonymous without access content",
            ctx: anonymous(&[]),
            stages: live.clone(),
        },
        Viewer {
            name: "anonymous with a type grant",
            ctx: anonymous(&[content, &old_a]),
            stages: live.clone(),
        },
        Viewer {
            name: "anonymous reading the Internal stage",
            ctx: anonymous(&[content]),
            stages: staged(internal),
        },
    ];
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
    let mut authors = vec![Uuid::nil()];
    for (i, (label, permissions, stages, standing)) in signed_in.into_iter().enumerate() {
        let id = make_user(app, &name(&format!("u{i}"))).await;
        if let Some(role) = standing {
            for g in &group_ids {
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
        });
    }
    viewers.push(Viewer {
        name: "administrator",
        ctx: creator,
        stages: staged(internal),
    });

    let marker = format!("agree{sfx}");
    let mut made = Vec::new();
    for n in 0..ITEMS {
        let id = Uuid::now_v7();
        let item_type = match rng.gen_range(0..10) {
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
                .add_content(group_ids[rng.gen_range(0..2)], id)
                .await
                .expect("list the item in a group");
        }
        made.push(id);
    }
    let items = Item::find_by_ids(&app.db, &made).await.expect("the items");
    assert_eq!(items.len(), ITEMS);
    Site {
        marker,
        types: vec![a, b, comment],
        items,
        viewers,
    }
}

/// Every page of 300 random gathers, as random viewers, holds the rows and
/// reports the total that filtering the whole listing with `check_access`
/// and then cutting pages gives.
#[test]
fn a_page_without_an_access_plugin_is_filter_then_paginate() {
    run_test(async {
        let app = plain_app();
        let mut rng = StdRng::seed_from_u64(SEED);
        let site = Box::pin(generate(app, &mut rng)).await;

        let mut allowed: Vec<HashSet<Uuid>> = Vec::new();
        for viewer in &site.viewers {
            let mut seen = HashSet::new();
            for item in &site.items {
                if app
                    .state
                    .items()
                    .check_access(item, "view", &viewer.ctx)
                    .await
                    .expect("the check")
                {
                    seen.insert(item.id);
                }
            }
            allowed.push(seen);
        }
        // Agreement about nothing would prove nothing: the viewers differ.
        let distinct: BTreeMap<usize, usize> =
            allowed.iter().fold(BTreeMap::new(), |mut counts, seen| {
                *counts.entry(seen.len()).or_default() += 1;
                counts
            });
        assert!(
            distinct.len() >= 8,
            "visible items by viewers: {distinct:?}"
        );

        let mut wrong = Vec::new();
        for case in 0..CASES {
            let at = case % site.viewers.len();
            let viewer = &site.viewers[at];
            let of_type = (rng.gen_bool(0.7)).then(|| &site.types[rng.gen_range(0..3)]);
            let kinds: &[&str] = if rng.gen_bool(0.3) {
                &["content", "comment"]
            } else {
                &["content"]
            };
            let status = rng.gen_bool(0.3).then(|| rng.gen_range(0..2_i64));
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
                filters
                    .push(json!({ "field": "language", "operator": "equals", "value": language }));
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
                let result = read(
                    app,
                    &definition,
                    per_page as u32,
                    page as u32,
                    &viewer.stages,
                    &context,
                )
                .await;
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
        }
        assert!(
            wrong.is_empty(),
            "{} pages of {CASES} gathers disagree with check_access (seed {SEED}):\n{}",
            wrong.len(),
            wrong
                .iter()
                .take(10)
                .cloned()
                .collect::<Vec<_>>()
                .join("\n")
        );
    });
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
/// every page's result.
async fn walk(
    app: &TestApp,
    definition: &QueryDefinition,
    per_page: u32,
) -> (Vec<Uuid>, Vec<GatherResult>) {
    let mut context = as_viewer(anonymous(&["access content"]));
    let (mut seen, mut pages) = (Vec::new(), Vec::new());
    let mut page = 1;
    loop {
        let result = read(app, definition, per_page, page, &[LIVE_STAGE_ID], &context).await;
        seen.extend(ids(&result));
        let more = result.has_next;
        page += 1;
        context.page_at = result.page_at.get(&page).cloned();
        pages.push(result);
        if !more {
            return (seen, pages);
        }
        assert!(page <= LONG as u32, "the pager never ends");
    }
}

/// The statements over `item` that reading page `page` of 20 runs, as the
/// profile keeps them: lower case, every value a `?`.
async fn item_statements(app: &TestApp, definition: &QueryDefinition, page: u32) -> Vec<String> {
    let request = Arc::new(RequestProfile::new(None, true));
    let context = as_viewer(anonymous(&["access content"]));
    profile::scope(
        request.clone(),
        read(app, definition, 20, page, &[LIVE_STAGE_ID], &context),
    )
    .await;
    request
        .snapshot()
        .statements
        .into_iter()
        .filter(|s| s.contains("from \"item\""))
        .collect()
}

#[test]
fn a_listing_past_the_scan_cap_pages_to_its_end() {
    run_test(async {
        let app = plain_app();
        let (definition, newest_first) = long_listing(app).await;
        let (seen, pages) = walk(app, &definition, 20).await;
        assert!(
            pages
                .iter()
                .all(|p| p.total == LONG as u64 && !p.total_is_lower_bound),
            "the first page's total is {}",
            pages[0].total
        );
        assert_eq!((pages[0].total_pages, pages.len()), (179, 179));
        assert!(seen == newest_first, "every item once, newest first");
    });
}

#[test]
fn a_counted_page_is_one_count_and_one_page_query() {
    run_test(async {
        let app = plain_app();
        let (definition, _) = long_listing(app).await;
        for page in [1, 100] {
            let statements = item_statements(app, &definition, page).await;
            let counts = statements
                .iter()
                .filter(|s| s.starts_with("select count(*)"))
                .count();
            assert_eq!((statements.len(), counts), (2, 1), "{statements:#?}");
        }
        let past_the_end = item_statements(app, &definition, 180).await;
        assert_eq!(past_the_end.len(), 1, "only the count: {past_the_end:#?}");
    });
}

/// The gather's own field takes the row's `type` key, so the row does not say
/// which type's limits apply: it is withheld, as the scan withholds it, and
/// its limited field with it.
#[test]
fn a_row_that_hides_its_type_never_shows_a_limited_field() {
    run_test(async {
        let app = plain_app();
        let sfx = suffix();
        clean_up_after(app, &sfx);
        let item_type = format!("b507limit{sfx}");
        make_type(app, &item_type, "content").await;
        sqlx::query("UPDATE item_type SET settings = $1 WHERE type = $2")
            .bind(json!({ "fields": [{
                "field_name": "salary",
                "field_type": { "Text": { "max_length": null } },
                "label": "Salary",
                "settings": { "access": { "view": true } }
            }] }))
            .bind(&item_type)
            .execute(&app.db)
            .await
            .expect("limit the field");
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
        assert_eq!(
            (result.items.len(), result.total),
            (0, 0),
            "{:?}",
            result.items
        );
    });
}

#[test]
fn a_plugin_that_votes_on_access_keeps_the_scan() {
    run_test(async {
        let app = voting_app();
        let (definition, newest_first) = long_listing(app).await;
        let statements = item_statements(app, &definition, 1).await;
        assert!(
            statements.len() == 2
                && statements[0].starts_with("select jsonb_build_object")
                && !statements.iter().any(|s| s.contains("count(*)")),
            "a scan and a window: {statements:#?}"
        );
        let (seen, pages) = walk(app, &definition, 100).await;
        assert!(pages[0].total_is_lower_bound && pages[0].total == 1_000);
        assert!(seen == newest_first, "every item once, newest first");
    });
}
